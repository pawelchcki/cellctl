//! `rustix` ↔ `embedded-nal-async` glue + a tiny `block_on` so the rest of
//! the codebase, which is synchronous, can drive `reqwless` (which is async).
//!
//! Why this shape:
//!   * `reqwless` (the only mature `no_std` HTTP client) is async-only and
//!     wants `embedded-nal-async::TcpConnect` + `Dns` + `embedded-tls`.
//!   * Our exporter pump is a plain blocking thread.
//!   * Backing I/O is `rustix::net` syscalls (sync). Wrapping sync syscalls
//!     in `async fn` produces futures that *always* return `Poll::Ready`
//!     on first poll — so a one-shot poll-loop `block_on` is sufficient
//!     and will never spin (no waker plumbing needed).

use core::future::Future;
use core::pin::Pin;
use core::task::{Context, Poll, RawWaker, RawWakerVTable, Waker};

use alloc::format;
use alloc::vec;
use alloc::vec::Vec;

use core::net::{IpAddr, Ipv4Addr, SocketAddr};

use crate::telemetry::sink::{classify_status, Endpoint, SubmitError};

use core::time::Duration;

use rustix::fd::OwnedFd;
use rustix::io::Errno;
use rustix::net::{
    sockopt, AddressFamily, Ipv4Addr as RustixIpv4, RecvFlags, SendFlags,
    SocketAddrV4 as RustixSockaddrV4, SocketType,
};

/// Upper bound on any single blocking TCP syscall (connect / send / recv),
/// enforced via `SO_SNDTIMEO` / `SO_RCVTIMEO`. Generous because TLS record
/// reads over a congested cellular WAN are legitimately slow; the point is
/// "eventually returns", not latency policing.
const TCP_IO_TIMEOUT: Duration = Duration::from_secs(30);

/// Upper bound on the DNS UDP send/recv pair. Tighter than TCP: a resolver
/// that hasn't answered in 10 s isn't going to, and there is no retry layer
/// above this — better to surface `Timeout` than hang the CLI.
const DNS_TIMEOUT: Duration = Duration::from_secs(10);

const DNS_CLASS_IN: u16 = 1;

use embedded_io_async::{ErrorType, Read, Write};
use embedded_nal_async::{AddrType, Dns, TcpConnect};

#[derive(Debug)]
#[non_exhaustive]
pub enum NetError {
    /// Underlying syscall failed; the `Errno` distinguishes ECONNREFUSED /
    /// ETIMEDOUT / EHOSTUNREACH / ENETDOWN / EMFILE so logs can show why.
    Io(Errno),
    /// Peer closed the connection while we still had bytes to write
    /// (`send(2)` returned 0). Reads do *not* produce this: EOF on read is
    /// `Ok(0)` per the `embedded_io_async::Read` contract, and reqwless
    /// decides whether that EOF is clean (`Connection: close` body end) or
    /// truncation (mid-headers / mid-body → `ConnectionAborted`).
    Closed,
    /// A blocking socket operation exceeded its `SO_RCVTIMEO` /
    /// `SO_SNDTIMEO` deadline ([`TCP_IO_TIMEOUT`] / [`DNS_TIMEOUT`]).
    /// Distinct from `Io(ETIMEDOUT)` (kernel TCP gave up on retransmits) so
    /// logs say "our deadline fired" rather than implying a dead peer.
    Timeout,
    /// DNS query produced no answer, an error response, or a malformed
    /// reply. Distinct from `Io` because it indicates "name service can't
    /// answer" rather than "kernel-level network problem".
    Resolution,
    /// Requested operation isn't implemented (e.g. IPv6, reverse DNS).
    Unsupported,
    /// `getrandom(2)` failed. Kept distinct so the exporter doesn't claim
    /// a network problem when the failure was actually entropy.
    Random(Errno),
    /// `getrandom(2)` returned `Ok(0)` — kernel anomaly. Distinct from
    /// `Random(EAGAIN)` so logs don't lie about which errno the kernel
    /// returned.
    RandomZeroLength,
}

impl core::fmt::Display for NetError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "io: {e:?}"),
            Self::Closed => f.write_str("closed"),
            Self::Timeout => f.write_str("timed out"),
            Self::Resolution => f.write_str("dns resolution failed"),
            Self::Unsupported => f.write_str("unsupported"),
            Self::Random(e) => write!(f, "getrandom: {e:?}"),
            Self::RandomZeroLength => f.write_str("getrandom returned 0 bytes"),
        }
    }
}

// `embedded-io 0.7` requires the error type to also implement
// `core::error::Error` (stable in Rust 1.81+). The trait is empty for our
// purposes; we just opt in.
impl core::error::Error for NetError {}

impl embedded_io::Error for NetError {
    fn kind(&self) -> embedded_io::ErrorKind {
        use embedded_io::ErrorKind as K;
        match self {
            Self::Closed => K::ConnectionAborted,
            Self::Timeout => K::TimedOut,
            Self::Resolution => K::AddrNotAvailable,
            Self::Unsupported => K::Unsupported,
            Self::Random(_) | Self::RandomZeroLength => K::Other,
            Self::Io(e) => match *e {
                Errno::CONNREFUSED => K::ConnectionRefused,
                Errno::CONNRESET => K::ConnectionReset,
                Errno::CONNABORTED => K::ConnectionAborted,
                Errno::TIMEDOUT => K::TimedOut,
                Errno::HOSTUNREACH | Errno::NETUNREACH => K::AddrNotAvailable,
                Errno::INTR | Errno::AGAIN => K::Interrupted,
                _ => K::Other,
            },
        }
    }
}

/// Drive a future composed of strictly-synchronous async fns to completion.
///
/// SAFETY contract on callers: `f` must not depend on a real waker — every
/// poll must make progress. All futures we drive here (rustix-backed
/// async-fn wrappers + reqwless over them) satisfy this.
pub fn block_on<F: Future>(f: F) -> F::Output {
    fn raw_clone(_: *const ()) -> RawWaker {
        RawWaker::new(core::ptr::null(), &VTABLE)
    }
    fn raw_noop(_: *const ()) {}
    static VTABLE: RawWakerVTable = RawWakerVTable::new(raw_clone, raw_noop, raw_noop, raw_noop);

    let waker = unsafe { Waker::from_raw(RawWaker::new(core::ptr::null(), &VTABLE)) };
    let mut cx = Context::from_waker(&waker);
    let mut fut = f;
    let mut pinned = unsafe { Pin::new_unchecked(&mut fut) };
    loop {
        match pinned.as_mut().poll(&mut cx) {
            Poll::Ready(v) => return v,
            Poll::Pending => core::hint::spin_loop(),
        }
    }
}

// ---------- RNG ----------

/// Fill `buf` entirely from `getrandom(2)`, retrying on `EINTR` and short
/// reads. Shared by [`tls_seed`] (handshake nonces) and the DNS transaction
/// ID; both must not fall back to a predictable source on failure.
fn getrandom_exact(buf: &mut [u8]) -> Result<(), NetError> {
    let mut filled = 0;
    while filled < buf.len() {
        match rustix::rand::getrandom(&mut buf[filled..], rustix::rand::GetRandomFlags::empty()) {
            Ok(n) if n > 0 => filled += n,
            Ok(_) => return Err(NetError::RandomZeroLength),
            Err(Errno::INTR) => continue,
            Err(e) => return Err(NetError::Random(e)),
        }
    }
    Ok(())
}

/// 64-bit seed sourced from `getrandom(2)` for `embedded-tls`. The value
/// is what reqwless threads through `TlsConfig::new(seed, …)`; embedded-tls
/// uses it to seed an internal RNG for handshake nonces. We *must not*
/// reuse seeds across handshakes, so each call goes back to the kernel.
///
/// Returns `Result` instead of `expect("getrandom")` — the exporter thread
/// runs unsupervised, and aborting it would silently kill telemetry
/// forever on a router that hits a transient `getrandom` failure.
pub fn tls_seed() -> Result<u64, NetError> {
    #[cfg(any(test, feature = "testing"))]
    {
        test_hook::TLS_SEED_CALLS.fetch_add(1, core::sync::atomic::Ordering::SeqCst);
        if let Some(f) = *test_hook::TLS_SEED_OVERRIDE.lock() {
            return f();
        }
    }
    let mut buf = [0u8; 8];
    getrandom_exact(&mut buf)?;
    Ok(u64::from_ne_bytes(buf))
}

/// Random DNS transaction ID. A fixed ID would let an off-path attacker
/// pre-compute spoofed answers; with `connect(2)` filtering source addr and
/// a random 16-bit ID, blind spoofing needs both the ephemeral port and this
/// value.
fn dns_txid() -> Result<u16, NetError> {
    let mut buf = [0u8; 2];
    getrandom_exact(&mut buf)?;
    Ok(u16::from_ne_bytes(buf))
}

/// Test-only override of [`tls_seed`]. Lets tests prove that `tls_seed` is
/// *not* called on the plain-HTTP path (the OpenWrt-target hot constraint)
/// and exercise the `Entropy` failure mode without an unseeded kernel.
///
/// The hook is gated behind `cfg(test)` / `feature = "testing"` so release
/// builds carry zero overhead. Production `tls_seed` calls go straight to
/// `getrandom(2)`.
#[cfg(any(test, feature = "testing"))]
pub mod test_hook {
    use super::NetError;
    use core::sync::atomic::AtomicUsize;
    use spin::Mutex;

    type TlsSeedOverride = Option<fn() -> Result<u64, NetError>>;

    pub(super) static TLS_SEED_OVERRIDE: Mutex<TlsSeedOverride> = Mutex::new(None);
    pub(super) static TLS_SEED_CALLS: AtomicUsize = AtomicUsize::new(0);

    /// Held by tests that install a `tls_seed` override or read the call
    /// counter. Without it, parallel tests would race: one test's mock
    /// would intercept another test's `tls_seed`.
    pub static TLS_SEED_TEST_LOCK: Mutex<()> = Mutex::new(());

    pub fn set_tls_seed_override(f: Option<fn() -> Result<u64, NetError>>) {
        *TLS_SEED_OVERRIDE.lock() = f;
    }

    pub fn tls_seed_call_count() -> usize {
        TLS_SEED_CALLS.load(core::sync::atomic::Ordering::SeqCst)
    }
}

// ---------- TCP ----------

/// Map a blocking-socket syscall errno, turning the `SO_RCVTIMEO` /
/// `SO_SNDTIMEO` expiry signal (`EAGAIN`/`EWOULDBLOCK` — same value on
/// Linux, but rustix models them as distinct consts) into
/// [`NetError::Timeout`]. Only correct on *blocking* sockets, where
/// `EAGAIN` cannot mean "no data yet, poll again".
fn map_blocking_errno(e: Errno) -> NetError {
    if e == Errno::AGAIN || e == Errno::WOULDBLOCK {
        NetError::Timeout
    } else {
        NetError::Io(e)
    }
}

/// Retry `recv(2)` on `EINTR`. With `SO_RCVTIMEO` installed Linux does not
/// always restart interrupted socket syscalls after stop/continue signals, so
/// treat `EINTR` like `getrandom_exact` does: transient, not an I/O failure.
fn recv_retry(fd: &impl rustix::fd::AsFd, buf: &mut [u8]) -> Result<usize, NetError> {
    loop {
        match rustix::net::recv(fd, &mut *buf, RecvFlags::empty()) {
            Ok((n, _)) => return Ok(n),
            Err(Errno::INTR) => continue,
            Err(e) => return Err(map_blocking_errno(e)),
        }
    }
}

/// Retry `send(2)` on `EINTR`; see [`recv_retry`] for why timeout-enabled
/// sockets need explicit restart handling.
fn send_retry(fd: &impl rustix::fd::AsFd, buf: &[u8]) -> Result<usize, NetError> {
    loop {
        match rustix::net::send(fd, buf, SendFlags::empty()) {
            Ok(n) => return Ok(n),
            Err(Errno::INTR) => continue,
            Err(e) => return Err(map_blocking_errno(e)),
        }
    }
}

pub struct RustixStream {
    fd: OwnedFd,
}

impl ErrorType for RustixStream {
    type Error = NetError;
}

impl Read for RustixStream {
    /// EOF is `Ok(0)`, per the `embedded_io_async::Read` contract. reqwless
    /// depends on that: a `Connection: close` response without
    /// `Content-Length`/chunked framing is read to EOF (RFC 7230 §3.3.3
    /// pt. 7), and its `BodyReader::ToEnd` treats `Ok(0)` as "body
    /// complete". Truncation detection is reqwless's job — it maps `Ok(0)`
    /// mid-headers or mid fixed-length body to `Error::ConnectionAborted`
    /// itself — so returning `Err(Closed)` here would misreport every
    /// well-formed read-to-end body as aborted.
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, NetError> {
        recv_retry(&self.fd, buf)
    }
}

impl Write for RustixStream {
    /// `embedded_io_async::Write::write` is allowed to short-write; reqwless
    /// composes via `write_all` which loops over partials, so a strict
    /// single-syscall impl is contract-correct. We loop here anyway as
    /// belt-and-suspenders: our `send(2)` is over a blocking socket and a
    /// short return under signal/buffer pressure would otherwise depend on
    /// the caller doing the right thing.
    async fn write(&mut self, buf: &[u8]) -> Result<usize, NetError> {
        let mut written = 0;
        while written < buf.len() {
            let n = send_retry(&self.fd, &buf[written..])?;
            if n == 0 {
                return Err(NetError::Closed);
            }
            written += n;
        }
        Ok(written)
    }
    async fn flush(&mut self) -> Result<(), NetError> {
        Ok(())
    }
}

#[derive(Clone, Copy, Default)]
pub struct RustixTcp {
    /// Optional source IP to `bind(2)` before `connect(2)` so the kernel's
    /// rt_lookup picks the matching interface. `None` lets the routing
    /// table choose. Used by `cellctl operator --bind <ip>` to pin traffic
    /// to the cellular WAN (or any other interface) when the default route
    /// would otherwise pick the LAN side.
    bind: Option<Ipv4Addr>,
}

impl RustixTcp {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_bind(bind: Ipv4Addr) -> Self {
        Self { bind: Some(bind) }
    }
}

impl TcpConnect for RustixTcp {
    type Error = NetError;
    type Connection<'a> = RustixStream;

    async fn connect(&self, remote: SocketAddr) -> Result<RustixStream, NetError> {
        let fd = rustix::net::socket(AddressFamily::INET, SocketType::STREAM, None)
            .map_err(NetError::Io)?;
        if let Some(src) = self.bind {
            let octets = src.octets();
            let bind_sa = RustixSockaddrV4::new(
                RustixIpv4::new(octets[0], octets[1], octets[2], octets[3]),
                0,
            );
            rustix::net::bind(&fd, &bind_sa).map_err(NetError::Io)?;
        }
        let v4 = match remote {
            SocketAddr::V4(v4) => v4,
            // IPv4 only. Datadog and most intakes are dual-stack so A-record
            // resolution suffices; AAAA support would need a parallel path
            // through connect + SocketAddrV6 and a different `RustixSockaddr`.
            SocketAddr::V6(_) => return Err(NetError::Unsupported),
        };
        let octets = v4.ip().octets();
        let sa = RustixSockaddrV4::new(
            RustixIpv4::new(octets[0], octets[1], octets[2], octets[3]),
            v4.port(),
        );
        // Bound every blocking syscall on this socket. `SO_SNDTIMEO` also
        // caps blocking `connect(2)` on Linux — on expiry it fails with
        // `EINPROGRESS` — which keeps this a plain blocking socket instead
        // of a nonblocking + poll dance.
        sockopt::set_socket_timeout(&fd, sockopt::Timeout::Send, Some(TCP_IO_TIMEOUT))
            .map_err(NetError::Io)?;
        sockopt::set_socket_timeout(&fd, sockopt::Timeout::Recv, Some(TCP_IO_TIMEOUT))
            .map_err(NetError::Io)?;
        // Do not retry `EINTR` from `connect(2)`: after interruption the
        // connection attempt may still be in progress in the kernel, and
        // blindly issuing another `connect` would race that state.
        rustix::net::connect(&fd, &sa).map_err(|e| {
            if e == Errno::INPROGRESS {
                NetError::Timeout
            } else {
                map_blocking_errno(e)
            }
        })?;
        Ok(RustixStream { fd })
    }
}

// ---------- DNS ----------

/// Stateless A-record resolver pointing at a fixed UDP DNS server. The
/// resolver IP is caller-supplied; no retry, no truncation handling, no
/// fallback. The socket is `connect(2)`ed to the resolver so the kernel
/// rejects datagrams from other sources and surfaces ICMP port-unreachable
/// as `ECONNREFUSED`; the reply must echo our random transaction ID, carry
/// QR=response, and rcode 0, else the lookup fails as [`NetError::Resolution`].
/// Both send and recv are bounded by [`DNS_TIMEOUT`].
pub struct DnsResolver {
    server: RustixSockaddrV4,
    /// Optional source IP for the DNS UDP socket. Same motivation as
    /// `RustixTcp::bind` — pin DNS to the same interface the TCP request
    /// will use, otherwise the carrier-side resolver may not be reachable
    /// from the bound source.
    bind: Option<Ipv4Addr>,
}

impl DnsResolver {
    pub fn new(server_v4_octets: [u8; 4], port: u16) -> Self {
        DnsResolver {
            server: RustixSockaddrV4::new(
                RustixIpv4::new(
                    server_v4_octets[0],
                    server_v4_octets[1],
                    server_v4_octets[2],
                    server_v4_octets[3],
                ),
                port,
            ),
            bind: None,
        }
    }

    pub fn with_bind(mut self, bind: Ipv4Addr) -> Self {
        self.bind = Some(bind);
        self
    }

    fn resolve_v4(&self, host: &str) -> Result<Ipv4Addr, NetError> {
        use dns_protocol::{Flags, Message, Question, ResourceRecord, ResourceType};

        let txid = dns_txid()?;

        let mut questions = [Question::new(host, ResourceType::A, DNS_CLASS_IN)];
        let mut authority: [ResourceRecord; 0] = [];
        let mut additional: [ResourceRecord; 0] = [];

        let mut flags = Flags::standard_query();
        flags.set_recursive(true);
        let query = Message::new(
            txid,
            flags,
            &mut questions,
            &mut [],
            &mut authority,
            &mut additional,
        );

        let mut tx = vec![0u8; query.space_needed()];
        let n = query.write(&mut tx).map_err(|_| NetError::Resolution)?;

        let fd = rustix::net::socket(AddressFamily::INET, SocketType::DGRAM, None)
            .map_err(NetError::Io)?;
        if let Some(src) = self.bind {
            let octets = src.octets();
            let bind_sa = RustixSockaddrV4::new(
                RustixIpv4::new(octets[0], octets[1], octets[2], octets[3]),
                0,
            );
            rustix::net::bind(&fd, &bind_sa).map_err(NetError::Io)?;
        }
        // connect(2) instead of sendto on an unconnected socket: the kernel
        // then drops datagrams from any other source (first line of spoofing
        // defence) and delivers ICMP port-unreachable as ECONNREFUSED on the
        // next recv instead of leaving us blocked forever.
        rustix::net::connect(&fd, &self.server).map_err(NetError::Io)?;
        sockopt::set_socket_timeout(&fd, sockopt::Timeout::Send, Some(DNS_TIMEOUT))
            .map_err(NetError::Io)?;
        sockopt::set_socket_timeout(&fd, sockopt::Timeout::Recv, Some(DNS_TIMEOUT))
            .map_err(NetError::Io)?;
        send_retry(&fd, &tx[..n])?;

        let mut rx = [0u8; 512];
        let n = recv_retry(&fd, &mut rx)?;

        parse_dns_reply(txid, &rx[..n])
    }
}

/// Validate + extract the first A record from a raw DNS reply datagram.
///
/// Rejects (as [`NetError::Resolution`]) replies whose transaction ID does
/// not match `txid` (blind-spoof defence — the source address is already
/// filtered by the connected socket), whose QR bit still says "query", or
/// whose rcode is non-zero (SERVFAIL / NXDOMAIN / REFUSED …).
///
/// Pure function over bytes so tests can exercise the validation matrix
/// without a socket.
fn parse_dns_reply(txid: u16, raw: &[u8]) -> Result<Ipv4Addr, NetError> {
    use dns_protocol::{
        Message, MessageType, Question, ResourceRecord, ResourceType, ResponseCode,
    };

    let mut questions = [Question::new("", ResourceType::A, DNS_CLASS_IN)];
    let mut answers = [ResourceRecord::default(); 16];
    let mut authority = [ResourceRecord::default(); 4];
    let mut additional = [ResourceRecord::default(); 4];

    let resp = Message::read(
        raw,
        &mut questions,
        &mut answers,
        &mut authority,
        &mut additional,
    )
    .map_err(|_| NetError::Resolution)?;

    if resp.id() != txid
        || resp.flags().qr() != MessageType::Reply
        || resp.flags().response_code() != ResponseCode::NoError
    {
        return Err(NetError::Resolution);
    }

    let questions = resp.questions();
    if questions.len() != 1 {
        return Err(NetError::Resolution);
    }
    let question = &questions[0];
    if question.ty() != ResourceType::A || question.class() != DNS_CLASS_IN {
        return Err(NetError::Resolution);
    }

    for ans in resp.answers() {
        if ans.ty() == ResourceType::A && ans.class() == DNS_CLASS_IN {
            let data = ans.data();
            if data.len() == 4 {
                return Ok(Ipv4Addr::new(data[0], data[1], data[2], data[3]));
            }
        }
    }
    Err(NetError::Resolution)
}

impl Dns for DnsResolver {
    type Error = NetError;

    async fn get_host_by_name(&self, host: &str, _addr: AddrType) -> Result<IpAddr, NetError> {
        self.resolve_v4(host).map(IpAddr::V4)
    }

    async fn get_host_by_address(
        &self,
        _addr: IpAddr,
        _result: &mut [u8],
    ) -> Result<usize, NetError> {
        Err(NetError::Unsupported)
    }
}

// ---------- HTTP ----------

/// TLS read buffer, write buffer, and handshake seed for one submission.
pub type TlsResources = (Vec<u8>, Vec<u8>, u64);

/// Allocate the TLS read/write buffers and handshake seed iff
/// `endpoint.tls`. Extracted so unit tests can pin the OpenWrt-critical
/// invariant: plain-HTTP submissions must NOT call `tls_seed()` and must
/// NOT allocate the two 16 KiB record buffers.
pub fn tls_resources_for(endpoint: &Endpoint) -> Result<Option<TlsResources>, SubmitError> {
    if !endpoint.tls {
        return Ok(None);
    }
    let seed = tls_seed().map_err(|e| {
        let cause = alloc::format!("{e}");
        let cause_ref = cause.as_str();
        crate::log_warn!(
            target: "telemetry::net",
            "tls_seed failed; submit aborted";
            cause = cause_ref,
        );
        SubmitError::Entropy
    })?;
    Ok(Some((vec![0u8; 16640], vec![0u8; 16640], seed)))
}

/// POST `body` to `endpoint` with the given headers, over rustix-backed
/// TCP/UDP and (optionally) `embedded-tls`. Used by the Datadog v2 and
/// OTLP/HTTP metric sinks.
///
/// The `Content-Type` is part of `headers` rather than a separate parameter
/// so callers can pick `application/json`, `application/x-protobuf`, … as
/// needed; auth headers (e.g. `DD-API-KEY`) follow the same path.
///
/// TLS posture: encryption ON, certificate verification OFF. See the
/// per-sink docs for the trust-store follow-up.
///
/// Underlying transport-level details (`reqwless::Error`, `NetError`,
/// `Errno`) are logged at `Warn` *before* being mapped to the coarser
/// `SubmitError` bucket — that way the operator's "why did connect fail"
/// question is answerable from logs even though the type doesn't carry it.
pub fn http_post(
    endpoint: &Endpoint,
    headers: &[(&str, &str)],
    body: &[u8],
) -> Result<(), SubmitError> {
    use reqwless::client::{HttpClient, TlsConfig, TlsVerify};
    use reqwless::request::{Method, RequestBuilder};

    if endpoint.host.is_empty() {
        return Err(SubmitError::BadEndpoint);
    }

    // TODO(dns-config): take the resolver from CLI / /etc/resolv.conf;
    // hardcoding 1.1.1.1 buys us a working default. UDP/53 only.
    let dns = DnsResolver::new([1, 1, 1, 1], 53);
    let tcp = RustixTcp::new();

    let scheme = if endpoint.tls { "https" } else { "http" };
    let url = format!(
        "{}://{}:{}{}",
        scheme, endpoint.host, endpoint.port, endpoint.path
    );

    // 4 KiB HTTP rx slab is needed for both HTTP and HTTPS. The TLS-only
    // pieces are gated by `tls_resources_for` so a future refactor that
    // pulls `TlsConfig::new` out of the `if let` branch can't silently
    // hand `embedded-tls` zero-byte buffers. Heap-allocated so we don't
    // push 37 KiB of stack on musl/OpenWrt where thread stacks are tight.
    let mut rx: Vec<u8> = vec![0u8; 4096];
    let mut tls_bufs = tls_resources_for(endpoint)?;

    let host_ref = endpoint.host.as_str();
    let url_ref = url.as_str();

    block_on(async {
        let mut client = if let Some((tls_read, tls_write, seed)) = tls_bufs.as_mut() {
            let tls_cfg = TlsConfig::new(*seed, tls_read, tls_write, TlsVerify::None);
            HttpClient::new_with_tls(&tcp, &dns, tls_cfg)
        } else {
            HttpClient::new(&tcp, &dns)
        };

        let mut req = client
            .request(Method::POST, &url)
            .await
            .map_err(|e| {
                // reqwless collapses DNS / TCP-connect / TLS-handshake into
                // one error type; the Debug rendering is the operator's only
                // hint as to which one fired.
                let cause = alloc::format!("{e:?}");
                let cause_ref = cause.as_str();
                crate::log_warn!(
                    target: "telemetry::net",
                    "http connect/handshake failed";
                    host = host_ref,
                    url = url_ref,
                    cause = cause_ref,
                );
                SubmitError::Connect
            })?
            .body(body)
            .headers(headers);

        let resp = req.send(&mut rx).await.map_err(|e| {
            let cause = alloc::format!("{e:?}");
            let cause_ref = cause.as_str();
            crate::log_warn!(
                target: "telemetry::net",
                "http send/receive failed";
                host = host_ref,
                url = url_ref,
                cause = cause_ref,
            );
            SubmitError::Io
        })?;

        classify_status(resp.status.0)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::telemetry::sink::Endpoint;

    /// AF_UNIX stream pair standing in for a TCP connection; `RustixStream`
    /// only needs an fd that supports `recv`/`send`.
    fn stream_pair() -> (RustixStream, OwnedFd) {
        let (a, b) = rustix::net::socketpair(
            AddressFamily::UNIX,
            SocketType::STREAM,
            rustix::net::SocketFlags::empty(),
            None,
        )
        .unwrap();
        (RustixStream { fd: a }, b)
    }

    /// EOF must surface as `Ok(0)` (embedded-io contract), not
    /// `Err(Closed)` — reqwless's read-to-end body path depends on it.
    #[test]
    fn read_returns_ok_zero_on_eof() {
        let (mut stream, peer) = stream_pair();
        rustix::net::send(&peer, b"hi", SendFlags::empty()).unwrap();
        drop(peer); // EOF after the two buffered bytes

        let mut buf = [0u8; 8];
        assert_eq!(block_on(stream.read(&mut buf)).unwrap(), 2);
        assert_eq!(&buf[..2], b"hi");
        assert_eq!(
            block_on(stream.read(&mut buf)).unwrap(),
            0,
            "EOF must be Ok(0), not an error"
        );
    }

    /// `SO_RCVTIMEO` expiry (EAGAIN on a blocking socket) must map to
    /// `NetError::Timeout`, the CLI's "timed out" signal.
    #[test]
    fn read_timeout_maps_to_net_error_timeout() {
        let (mut stream, _peer) = stream_pair();
        sockopt::set_socket_timeout(
            &stream.fd,
            sockopt::Timeout::Recv,
            Some(Duration::from_millis(20)),
        )
        .unwrap();

        let mut buf = [0u8; 8];
        let r = block_on(stream.read(&mut buf));
        assert!(
            matches!(r, Err(NetError::Timeout)),
            "recv deadline must surface as Timeout, got {r:?}"
        );
    }

    /// Serialize a DNS reply with the given id / QR / rcode around a single
    /// A record.
    fn make_reply(
        id: u16,
        qr: dns_protocol::MessageType,
        rcode: dns_protocol::ResponseCode,
        a: [u8; 4],
    ) -> Vec<u8> {
        use dns_protocol::{Flags, Message, Question, ResourceRecord, ResourceType};
        let mut questions = [Question::new("example.com", ResourceType::A, DNS_CLASS_IN)];
        let mut answers = [ResourceRecord::new(
            "example.com",
            ResourceType::A,
            DNS_CLASS_IN,
            60,
            &a,
        )];
        let mut flags = Flags::standard_query();
        flags.set_qr(qr);
        flags.set_response_code(rcode);
        let msg = Message::new(id, flags, &mut questions, &mut answers, &mut [], &mut []);
        let mut buf = vec![0u8; msg.space_needed()];
        let n = msg.write(&mut buf).unwrap();
        buf.truncate(n);
        buf
    }

    fn write_dns_reply<'a>(
        id: u16,
        questions: &mut [dns_protocol::Question<'a>],
        answers: &mut [dns_protocol::ResourceRecord<'a>],
        authority: &mut [dns_protocol::ResourceRecord<'a>],
        additional: &mut [dns_protocol::ResourceRecord<'a>],
    ) -> Vec<u8> {
        use dns_protocol::{Flags, Message, MessageType, ResponseCode};

        let mut flags = Flags::standard_query();
        flags.set_qr(MessageType::Reply);
        flags.set_response_code(ResponseCode::NoError);
        let msg = Message::new(id, flags, questions, answers, authority, additional);
        let mut buf = vec![0u8; msg.space_needed()];
        let n = msg.write(&mut buf).unwrap();
        buf.truncate(n);
        buf
    }

    #[test]
    fn dns_reply_valid_is_accepted() {
        use dns_protocol::{MessageType, ResponseCode};
        let raw = make_reply(
            0x1234,
            MessageType::Reply,
            ResponseCode::NoError,
            [93, 184, 216, 34],
        );
        assert_eq!(
            parse_dns_reply(0x1234, &raw).unwrap(),
            Ipv4Addr::new(93, 184, 216, 34)
        );
    }

    #[test]
    fn dns_reply_with_five_answers_is_accepted() {
        use dns_protocol::{Question, ResourceRecord, ResourceType};

        let cname = b"\x05alias\x07example\x03com\x00";
        let a1 = [10, 0, 0, 1];
        let a2 = [10, 0, 0, 2];
        let a3 = [10, 0, 0, 3];
        let a4 = [10, 0, 0, 4];
        let mut questions = [Question::new("example.com", ResourceType::A, DNS_CLASS_IN)];
        let mut answers = [
            ResourceRecord::new("example.com", ResourceType::CName, DNS_CLASS_IN, 60, cname),
            ResourceRecord::new("alias.example.com", ResourceType::A, DNS_CLASS_IN, 60, &a1),
            ResourceRecord::new("alias.example.com", ResourceType::A, DNS_CLASS_IN, 60, &a2),
            ResourceRecord::new("alias.example.com", ResourceType::A, DNS_CLASS_IN, 60, &a3),
            ResourceRecord::new("alias.example.com", ResourceType::A, DNS_CLASS_IN, 60, &a4),
        ];
        let raw = write_dns_reply(0x1234, &mut questions, &mut answers, &mut [], &mut []);

        assert_eq!(
            parse_dns_reply(0x1234, &raw).unwrap(),
            Ipv4Addr::new(10, 0, 0, 1)
        );
    }

    #[test]
    fn dns_reply_with_authority_and_additional_records_is_accepted() {
        use dns_protocol::{Question, ResourceRecord, ResourceType};

        let answer = [93, 184, 216, 34];
        let ns_name = b"\x02ns\x07example\x03com\x00";
        let ns_addr = [192, 0, 2, 53];
        let mut questions = [Question::new("example.com", ResourceType::A, DNS_CLASS_IN)];
        let mut answers = [ResourceRecord::new(
            "example.com",
            ResourceType::A,
            DNS_CLASS_IN,
            60,
            &answer,
        )];
        let mut authority = [ResourceRecord::new(
            "example.com",
            ResourceType::NS,
            DNS_CLASS_IN,
            60,
            ns_name,
        )];
        let mut additional = [ResourceRecord::new(
            "ns.example.com",
            ResourceType::A,
            DNS_CLASS_IN,
            60,
            &ns_addr,
        )];
        let raw = write_dns_reply(
            0x1234,
            &mut questions,
            &mut answers,
            &mut authority,
            &mut additional,
        );

        assert_eq!(
            parse_dns_reply(0x1234, &raw).unwrap(),
            Ipv4Addr::new(93, 184, 216, 34)
        );
    }

    #[test]
    fn dns_reply_skips_non_in_a_answers() {
        use dns_protocol::{Question, ResourceRecord, ResourceType};

        const DNS_CLASS_CH: u16 = 3;

        let ch_addr = [203, 0, 113, 9];
        let in_addr = [93, 184, 216, 34];
        let mut questions = [Question::new("example.com", ResourceType::A, DNS_CLASS_IN)];
        let mut answers = [
            ResourceRecord::new("example.com", ResourceType::A, DNS_CLASS_CH, 60, &ch_addr),
            ResourceRecord::new("example.com", ResourceType::A, DNS_CLASS_IN, 60, &in_addr),
        ];
        let raw = write_dns_reply(0x1234, &mut questions, &mut answers, &mut [], &mut []);
        assert_eq!(
            parse_dns_reply(0x1234, &raw).unwrap(),
            Ipv4Addr::new(93, 184, 216, 34)
        );

        let mut answers = [ResourceRecord::new(
            "example.com",
            ResourceType::A,
            DNS_CLASS_CH,
            60,
            &ch_addr,
        )];
        let raw = write_dns_reply(0x1234, &mut questions, &mut answers, &mut [], &mut []);
        assert!(matches!(
            parse_dns_reply(0x1234, &raw),
            Err(NetError::Resolution)
        ));
    }

    #[test]
    fn dns_reply_with_wrong_question_shape_is_rejected() {
        use dns_protocol::{Question, ResourceRecord, ResourceType};

        let addr = [93, 184, 216, 34];
        let mut questions = [Question::new(
            "example.com",
            ResourceType::AAAA,
            DNS_CLASS_IN,
        )];
        let mut answers = [ResourceRecord::new(
            "example.com",
            ResourceType::A,
            DNS_CLASS_IN,
            60,
            &addr,
        )];
        let raw = write_dns_reply(0x1234, &mut questions, &mut answers, &mut [], &mut []);
        assert!(matches!(
            parse_dns_reply(0x1234, &raw),
            Err(NetError::Resolution)
        ));

        let mut questions = [Question::new("example.com", ResourceType::A, 3)];
        let raw = write_dns_reply(0x1234, &mut questions, &mut answers, &mut [], &mut []);
        assert!(matches!(
            parse_dns_reply(0x1234, &raw),
            Err(NetError::Resolution)
        ));
    }

    #[test]
    fn dns_reply_with_wrong_txid_is_rejected() {
        use dns_protocol::{MessageType, ResponseCode};
        let raw = make_reply(
            0xCE11,
            MessageType::Reply,
            ResponseCode::NoError,
            [1, 2, 3, 4],
        );
        assert!(matches!(
            parse_dns_reply(0x1234, &raw),
            Err(NetError::Resolution)
        ));
    }

    #[test]
    fn dns_reply_with_query_qr_bit_is_rejected() {
        use dns_protocol::{MessageType, ResponseCode};
        let raw = make_reply(
            0x1234,
            MessageType::Query,
            ResponseCode::NoError,
            [1, 2, 3, 4],
        );
        assert!(matches!(
            parse_dns_reply(0x1234, &raw),
            Err(NetError::Resolution)
        ));
    }

    #[test]
    fn dns_reply_with_error_rcode_is_rejected() {
        use dns_protocol::{MessageType, ResponseCode};
        for rcode in [
            ResponseCode::ServerFailure,
            ResponseCode::NameError,
            ResponseCode::Refused,
        ] {
            let raw = make_reply(0x1234, MessageType::Reply, rcode, [1, 2, 3, 4]);
            assert!(
                matches!(parse_dns_reply(0x1234, &raw), Err(NetError::Resolution)),
                "rcode {rcode:?} must be rejected"
            );
        }
    }

    #[test]
    fn dns_txid_is_not_constant() {
        // 16 bits can collide, but 8 consecutive identical draws would mean
        // the RNG plumbing is broken (P ≈ 2^-105 for a real RNG).
        let first = dns_txid().unwrap();
        let all_same = (0..7).all(|_| dns_txid().unwrap() == first);
        assert!(!all_same, "dns_txid returned the same value 8 times");
    }

    #[test]
    fn block_on_returns_value_from_async_fn() {
        async fn answer() -> u32 {
            42
        }
        assert_eq!(block_on(answer()), 42);
    }

    #[test]
    fn block_on_handles_chained_awaits() {
        async fn step(x: u32) -> u32 {
            x + 1
        }
        async fn chain() -> u32 {
            step(step(step(0).await).await).await
        }
        assert_eq!(block_on(chain()), 3);
    }

    /// Plain-HTTP must not call `tls_seed()` and must not allocate the
    /// 16 KiB record buffers. This is the OpenWrt-target invariant gated
    /// by commit e7ceb08.
    #[test]
    fn tls_resources_skipped_for_plain_http() {
        let _guard = test_hook::TLS_SEED_TEST_LOCK.lock();
        let before = test_hook::tls_seed_call_count();

        let endpoint = Endpoint::for_test(
            alloc::string::String::from("example.com"),
            80,
            "/x".into(),
            false,
        );
        let r = tls_resources_for(&endpoint).expect("plain HTTP must not error");
        assert!(r.is_none(), "plain HTTP must not allocate TLS resources");

        let after = test_hook::tls_seed_call_count();
        assert_eq!(
            before, after,
            "tls_seed must not be called for plain HTTP (was {after}, expected {before})"
        );
    }

    /// HTTPS must allocate both 16 KiB record buffers and consult
    /// `tls_seed`. Mock the seed so the test doesn't depend on a seeded
    /// kernel CSPRNG.
    #[test]
    fn tls_resources_allocated_for_https() {
        let _guard = test_hook::TLS_SEED_TEST_LOCK.lock();
        test_hook::set_tls_seed_override(Some(|| Ok(0x4242_4242_4242_4242)));
        let before = test_hook::tls_seed_call_count();

        let endpoint = Endpoint::for_test(
            alloc::string::String::from("example.com"),
            443,
            "/x".into(),
            true,
        );
        let r = tls_resources_for(&endpoint).expect("https with mocked seed must succeed");
        let (read_buf, write_buf, seed) = r.expect("https must allocate TLS resources");
        assert_eq!(read_buf.len(), 16640, "read buffer must be 16 KiB");
        assert_eq!(write_buf.len(), 16640, "write buffer must be 16 KiB");
        assert_eq!(seed, 0x4242_4242_4242_4242, "seed must come from override");

        let after = test_hook::tls_seed_call_count();
        assert!(
            after > before,
            "tls_seed must be called for HTTPS (was {after}, expected > {before})"
        );

        test_hook::set_tls_seed_override(None);
    }

    /// `tls_seed` failure must surface as `SubmitError::Entropy` rather
    /// than aborting the exporter.
    #[test]
    fn tls_resources_propagates_entropy_failure() {
        let _guard = test_hook::TLS_SEED_TEST_LOCK.lock();
        test_hook::set_tls_seed_override(Some(|| Err(NetError::RandomZeroLength)));

        let endpoint = Endpoint::for_test(
            alloc::string::String::from("example.com"),
            443,
            "/x".into(),
            true,
        );
        let r = tls_resources_for(&endpoint);
        assert!(
            matches!(r, Err(SubmitError::Entropy)),
            "tls_seed failure must surface as SubmitError::Entropy, got {r:?}"
        );

        test_hook::set_tls_seed_override(None);
    }
}
