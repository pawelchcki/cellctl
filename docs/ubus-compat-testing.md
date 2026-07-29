# UBUS compat testing — target design

Status: landed (2026-07-11). Owner: ubus/{broker,testkit}. P1–P5 shipped
(strict skips, tap-everywhere canonical byte-diff across upstream/rs/parity/
golden arms, the LD_PRELOAD shim family, event-bus + backpressure + CLI
coverage); P6 shipped with a scope correction (see §P6); P7 report + CI
tooling shipped (`tools/compat-report.sh`, `.github/workflows/ubus-compat.yml`).
P8 (shim v2 + deflake + parallel, see §P8) added the per-connection tx-stall
shim + rs write governor (deterministic backpressure), the `stat_spoof.c` ACL
allow-via-file shim, CLI listen readiness barriers, loud tap quiescence,
contention-tolerant deadlines, and parallel-by-default runners.

Doctrine (unchanged): **ubusd-rs matches upstream `ubusd` byte-for-byte.** When any
arm catches a divergence, the rs broker is fixed and its smoke tests updated — the
assertion is never loosened. Reference revs are pinned in
`tools/ubusd-builder/Dockerfile` (libubox `17f527f`, ubus `24864e7`) and bumped
deliberately.

## 1. What exists today

> **Landed note (2026-07-11, expanded 2026-07-13).** The table below is the
> *pre-overhaul* baseline this design set out to improve. Every "Blind to" gap is
> now closed: the `ubusd_handshake` matrix runs upstream/rs/**parity**/**golden**
> arms with a tap-everywhere canonical byte-diff (P2/P3), skips are strict (P1),
> and the corpus spans events, backpressure, disconnect cleanup, and the CLI
> `listen`/`send` round-trip (P5). The strict `ubusd_handshake` matrix now has
> **311 arms** (~78 scenarios × upstream/rs/parity/golden, plus direct-harness
> 2-arm cases) including **nine real-libubus multi-role scenarios** (server /
> subscriber / publisher / event, driven by the `LibuboxHost` fixture — §P5.2);
> `ubusd_fd_passing` has **18 arms** (9 scenarios × upstream/rs, incl. libubus
> invoke-fd / reply-fd / notify-fanout-fd / two-fd-truncation edges),
> `ubus_cli_cross` has **30 arms** (15 scenarios × upstream/rs, incl. the json-c
> type sweep and `-S`/`-m`/`-M` flags), `ubusd_acl` has **108 arms** (27
> scenarios × upstream/rs/parity/**golden** — the golden arm unlocked by a fixed
> synthetic `testuser` identity from the `nss_spoof` shim — incl. obj-2 `query`
> and pre-HELLO credential-refusal pins). New direct-harness suites:
> `tests/ubusd_lifecycle.rs` (signals + socket-mode + SIGHUP ACL sequence event)
> and `tests/ubusd_concurrency.rs` (4-worker register/invoke/subscribe churn);
> `tests/daemon_ubus.rs` now exercises the **real** `build_object` daemon surface
> over both brokers through the real CLI (was an `#[ignore]`d rs-only stub).
> There are **102 goldens** (75 `ubusd_handshake` + 27 `ubusd_acl`); the P6
> robustness fuzzer remains in place.
> `tools/compat-report.sh` renders the live scenario × arm grid (464 matrix arms
> pass / 0 skip on a `.dep` machine).

| Piece | Catches | Blind to |
|---|---|---|
| `UbusdHarness` (upstream + rs spawn, uid-spoof `LD_PRELOAD`) | broker startup, per-test isolation | binary staleness, vacuous skips |
| `tests/ubusd_handshake.rs` (~17 rstest scenarios × upstream/rs) | decoded-view behavior parity | wire-level divergence our client tolerates (e.g. `hdr.peer` echo — client matches replies by seq only) |
| `tests/ubus_cli_cross.rs` (real `ubus` CLI × both brokers) | JSON→blobmsg→wire round-trip, real-client hangs | anything the 3 covered CLI verbs don't touch |
| `LibuboxClient` (FFI, `have_libubox` cfg) | libubox-shaped `UBUS_ATTR_DATA` against our server | silently stubs out when the cfg is unset (cache poisoning) |
| `WireTap` + `ubus/testkit/tests/wire_parity.rs` | byte-level broker divergence | only 1 scenario (empty LOOKUP); ids make other scenarios non-comparable raw |
| `ubus/broker/tests/smoke.rs` | rs-only invariants (backpressure, malformed frames, id exhaustion) | upstream's behavior for the same inputs (not matrixed) |
| uid-spoof shim (`getsockopt(SO_PEERCRED)` → 0:0:1, `mkdir` interposer) | unlocks non-root runs of upstream | ACL *deny* paths never exercised; single fixed identity |

## 2. Failure classes the design must kill

1. **Vacuous green.** `Ok(None)` → silent `return` → `ok`. Concrete incidents: the
   libubox-sys cache-poisoning episode (all libubox arms skip-passed for a whole
   session) and stale `target/debug/ubusd-rs` (harness spawns an old broker,
   `--lib`/`--no-run` never rebuilds it).
2. **Weak oracle.** Decoded-view assertions through our own (deliberately lenient)
   client cannot see whole divergence classes; the 2026-07-10 `hdr.peer`-echo bug is
   the type specimen — only real-libubus clients or a byte diff catch it.
3. **Upstream-required parity.** With no `.dep/bin/ubusd`, no parity checking happens
   at all. Every environment without the docker artefacts (fresh clone, most CI
   sandboxes) silently tests nothing.
4. **Coverage holes.** UNSUBSCRIBE, event broadcast (SEND/listen, `ubus.object.add`/
   `remove`), NOTIFY-with-acks, `list -v` signatures, ACL deny, disconnect cleanup,
   partial-write/fragmentation behavior, and the three known deliberate
   divergences (pathless ADD_OBJECT, OBJTYPE in ADD/REMOVE DATA replies,
   NOTIFY→INVOKE fan-out rewrite) live only in a memory file, not in the repo.
5. **Single fixed environment.** The uid-spoof hardcodes root; there is no way to
   present a non-root client, mixed identities, loadable ACL files, or degraded I/O
   (short writes, EINTR) to either broker.

## 3. Architecture

Seven pillars. Each is independently landable; ordering in §5.

### P1 — Strictness: skips are visible, and impossible where the deps exist

- `testkit::skip::or_skip(test: &str, reason: &str) -> !`-style helper replaces every
  silent `return`: always prints one `SKIP <test>: <reason>` line to stderr; under
  `CELLCTL_UBUS_COMPAT=require` it panics instead. All skip sites route through it
  (`spawn_or_skip`, `broker_matrix!` arms, `UbusCli::locate`, golden-fixture load).
- **Inconsistent build = hard error, not a skip**: if `.dep/bin/libubus.so` exists on
  disk but the `have_libubox` cfg is unset (the poisoning signature), the testkit
  panics unconditionally. Same if `.dep/bin/ubusd` exists but `locate_ubusd` fails.
  A legitimate skip is only "the dependency genuinely isn't there".
- `ubus/libubox-sys/build.rs` emits `cargo:rerun-if-changed` on the resolved `.dep`
  library/header paths (and on the *absence marker* — the probed directory), so a
  later-populated or touched `.dep` invalidates the cached failed probe.
- **Kill binary staleness with cargo artifact-dependencies** (nightly `bindeps`,
  already on pinned nightly): `ubus-testkit` declares
  `ubusd-rs = { path = "../broker", artifact = "bin" }`; `UbusdHarness::start_rust`
  uses `env!("CARGO_BIN_FILE_UBUSD_RS")` first. Cargo then guarantees the broker
  binary is rebuilt before any dependent test runs. Fallback if bindeps misbehaves:
  the pre-commit hook entry becomes `tools/cargo.sh build -p ubusd-rs && tools/cargo.sh test …`.
- Pre-commit: the upstream-handshake hook wraps in a script that exports
  `CELLCTL_UBUS_COMPAT=require` whenever `.dep/bin/ubusd` is present, so dev machines
  with the artefacts can never skip-pass. CI (once it exists, §5 phase 6) always
  builds `.dep` and always runs strict.

### P2 — The wire is the universal oracle: tap everything, canonicalize, diff

Today one scenario gets byte-parity; the other ~20 get decoded-view parity. Invert
that: **every matrix scenario runs through a `WireTap` and yields a canonical frame
transcript; cross-broker transcript equality is asserted automatically**, on top of
whatever the body already asserts.

- New fixture `CompatScenario`: `spawn broker → WireTap in front → run body with the
  tap's socket path → collect transcript`. The rstest bodies keep their existing
  assertions; the runner runs the body once per broker and diffs the two transcripts.
  (`broker_matrix!` stays for transport-level tests like `unix_sock.rs`; the scenario
  corpus consolidates on `CompatScenario` + rstest.)
- **Canonicalizer** (`testkit::canon`), the key new component:
  - decode each per-connection stream with `ubus::wire::Codec` (per direction;
    interleaving recorded by the tap's global arrival order);
  - build a bijection from broker-minted ids to `#0, #1, …` in first-appearance
    order and rewrite them everywhere they occur: `hdr.peer`, `ATTR_OBJID`,
    `ATTR_OBJTYPE`, and integer `id` fields inside DATA blobmsg payloads;
  - everything else must be **byte-exact** after re-encode: attr order, padding,
    lengths, status codes, method names. Scenarios that mint no ids (empty LOOKUP,
    PING, error paths) compare raw-byte-exact with no rewriting at all.
  - mismatch renders an aligned frame-by-frame decoded+hex diff (extend
    `wire_parity.rs`'s `render`).
  - No per-scenario normalization hooks. If a field legitimately can't compare, that
    is either a canonicalizer gap (fix it centrally) or an rs divergence (fix the
    broker). This keeps the doctrine enforceable.
- Multi-connection caveat: tap `conn` indices are accept-order; scenarios must open
  connections sequentially (all current ones do). Concurrency scenarios (P5) compare
  per-connection transcripts independently and only assert cross-connection ordering
  where the protocol guarantees it.
- Canonical id numbering derives from cross-connection *arrival* order
  (`canon.rs`), so a scenario that registered objects from two connections
  concurrently could number ids nondeterministically. This is latent (no current
  scenario does that) and **not** reintroduced by the parallel runner (§P7): each
  test owns its own broker + tap, so cross-test parallelism never interleaves two
  scenarios into one transcript. Left as-is deliberately — a fix would rewrite the
  arrival-order rule and re-baseline all 39 goldens for a case nothing hits.

Expected immediate effect: the three known deliberate divergences start failing the
matrix. That is the point — they get fixed in ubusd-rs (pathless ADD_OBJECT accepted;
OBJTYPE carried in ADD/REMOVE DATA replies, which requires the small type registry
`list -v` also needs; NOTIFY fan-out rewritten to INVOKE with re-stamped OBJID/peer),
with rs smoke tests updated per doctrine.

### P3 — Golden captures: parity without the upstream binary

Byte-parity must not depend on `.dep/bin/ubusd` being present.

- `tools/ubus-record` (a `ubus-testkit` bin target): runs the scenario corpus against
  upstream under `require` mode and writes
  `ubus/testkit/goldens/<scenario>.wire.json` — the canonical transcript (both
  directions, per connection, interleave order) plus a manifest: pinned ubus/libubox
  revs, scenario name, shim profile.
- New always-on arm `_golden`: a **wire replay VM** drives ubusd-rs from the golden:
  - walk the recorded event sequence; for client→broker frames, substitute bound ids
    (canonical holes → the ids the live rs broker actually minted, learned
    incrementally from its responses) and send the bytes;
  - for broker→client frames, receive with timeout, canonicalize, match against the
    golden frame, binding any new holes.
  - This works because every id a client sends was previously received (lookup →
    invoke); the recorder rejects scenarios violating that (none today).
  - Mirrors the repo's existing record/replay culture (`RecordingTransport` /
    `ReplayTransport` in at-engine, `dump.rs`).
- When upstream *is* present, the `_upstream` arm re-validates the golden against the
  live broker — so goldens can't drift, and a pinned-rev bump forcibly regenerates
  them (`tools/ubus-record` is the only writer; manifest rev mismatch fails the test).
- Net effect: a fresh clone with zero docker artefacts still runs full byte-parity of
  ubusd-rs against recorded upstream behavior, hermetically, in plain `cargo test`.

### P4 — LD_PRELOAD control plane (shipped)

The uid-spoof shim proved the pattern: syscall-surface interposition is the least
invasive way to control the environment a reference binary sees — no root, no
namespaces, no upstream patches. P4 ships a small shim family built by
`ubus/testkit/build.rs`, env-configured, and appended (never replacing)
`LD_PRELOAD`:

1. **`uid_spoof.c` as configurable peercred shim**:
   - default unchanged (`0:0:1` + the `mkdir` interposer);
   - `UBUS_TESTKIT_PEERCRED=uid:gid:pid` overrides the spoofed identity per broker
     process. This unlocks upstream ACL **deny** pins with a non-root client and no
     ACL files: named `ADD_OBJECT` must fail (probed live: upstream surfaces the
     denial as `UBUS_STATUS_INVALID_ARGUMENT` — the deny fires inside
     `ubusd_create_object`, whose NULL return maps to the generic argument error),
     pathless `ADD_OBJECT` still succeeds, and list-all `LOOKUP` succeeds. The
     same shim drives both upstream and ubusd-rs, whose libc SO_PEERCRED read is
     deliberately interposable, in the three-arm `ubusd_acl` parity suite;
   - `UBUS_TESTKIT_PEERCRED_SEQ=uid:gid:pid,uid:gid:pid,...` assigns identities per
     SO_PEERCRED query order. ubusd queries once per accepted client fd, so this is
     accept order in the harness. The last valid entry repeats, and SEQ takes
     precedence over `UBUS_TESTKIT_PEERCRED`;
   - `UBUS_TESTKIT_PEERCRED_FAIL=1` makes every `getsockopt(SO_PEERCRED)` return
     `-1`/`EINVAL` *after* forwarding to the real syscall (so `fault.c`'s accept
     counter stays coherent). Pins the pre-HELLO refusal path: both brokers close
     the fd before HELLO when the credential read fails (`ubusd_acl_init_client`
     returns -1 → connection freed; rs mirrors it in `accept_pending`).
1a. **`nss_spoof.c`** — synthetic NSS identity for host-independent ACL goldens.
   Interposes six symbols: `getpwuid`/`getgrgid` (upstream resolves the client's
   uid/gid → name at accept), `getpwnam`/`getgrnam` (upstream resolves ACL-file
   `user`/`group` names → uid/gid at load time — numeric matching), and
   `getpwuid_r`/`getgrgid_r` (ubusd-rs, through libc so it stays interposable).
   Knobs (all-unset ⇒ strict `RTLD_NEXT` pass-through): `UBUS_TESTKIT_NSS_USERS=`
   `uid:name,…`, `UBUS_TESTKIT_NSS_GROUPS=gid:name,…`, and
   `UBUS_TESTKIT_NSS_FAIL_UIDS=`/`UBUS_TESTKIT_NSS_FAIL_GIDS=` (a listed id fails the
   lookup — FAIL wins over a matching USERS/GROUPS entry; the `_r` not-found
   convention is `rc 0` + `*result = NULL`). The harness appends the shim **only**
   when a child env carries any `UBUS_TESTKIT_NSS_*` key, so the pre-existing matrix
   arms keep byte-identical `LD_PRELOAD` strings (and goldens). `ubusd_acl` uses it
   to pin a fixed `testuser`/`testgroup`/uid-1000 identity, which makes the
   forwarded-INVOKE USER/GROUP attrs machine-independent and **unlocks the ACL
   golden arm**. Latent divergence recorded here: upstream matches ACL entries
   *numerically* (names resolved at load), while ubusd-rs matches name strings — the
   shim keeps both views consistent, so a host whose real NSS disagrees never
   perturbs the goldens.
2. **`fault.c`** — degraded broker write-path torture + deterministic backpressure:
   - `UBUS_TESTKIT_MAX_WRITE=N`: cap every intercepted `write`/`send`/`sendmsg`/
     `writev` call at N bytes;
   - `UBUS_TESTKIT_EINTR_EVERY=K`: fail every K-th intercepted call with `EINTR`
     before writing (counter-based, no randomness);
   - `UBUS_TESTKIT_RX_EINTR_EVERY=K`: fail every K-th `read`/`recv`/`recvmsg` with
     `EINTR`, but **only on accepted-client fds** (marked via the same SO_PEERCRED
     bookkeeping, cleared on `close`) so ACL-file and `/proc` reads are never
     poisoned. Manual-only (not gated) — see below;
   - `UBUS_TESTKIT_TX_STALL_CONN=C` + `UBUS_TESTKIT_TX_STALL_AFTER_BYTES=M`:
     per-connection TX stall. Lets M bytes flow to the C-th accepted client
     (enough for HELLO + subscribe), then every further write to it returns
     `EAGAIN` forever — pinning upstream's real shed point deterministically
     with no kernel-buffer or scheduling luck. The target fd is found by
     **counting `getsockopt(SO_PEERCRED)` queries** (upstream queries once per
     accepted client, same mechanism as `PEERCRED_SEQ`), never by interposing
     `accept`; `close()` is interposed to clear per-fd stall state for fd reuse.
     `fault.c`'s `getsockopt` interposer is a strict pass-through (it forwards
     via `RTLD_NEXT` and only counts) so it chains cleanly with `uid_spoof.c`,
     which owns the credential rewrite;
   - honest scope: the write shims torture upstream `ubusd` only. `ubusd-rs` sends
     socket bytes through rustix raw syscalls, so libc write interposers cannot see
     that path. Its equivalent backpressure shed point is pinned by the
     `testing`-gated **write governor** (`Config::tx_governor`): after a per-peer
     byte budget the broker reports `WouldBlock` unconditionally, so the tx backlog
     grows by exact frame sizes to a precise `MAX_TX_BUF_BYTES` eviction
     (`slow_subscriber_evicted_when_tx_buf_caps`, smoke.rs). Zero cost in
     non-testing builds.
3. **`stat_spoof.c`** — root-owner spoofer for ACL allow-via-file:
   - upstream only trusts root-owned ACL JSON (`-A <dir>`; it stats each
     `<dir>/*.json` via `__xstat` and rejects any `st_uid != 0`), which a userland
     test can't create. The shim reports `st_uid=0`/`st_gid=0` (and clears
     group/other write bits) for paths under `UBUS_TESTKIT_STAT_ROOT_PREFIX`, so
     the test's ACL file loads and its grants take effect. `__xstat` is the primary
     interposer (what the pinned binary imports); `stat`/`lstat`/`statx`/the
     `64`/`at`/`l` variants are covered defensively.
4. **Fault profile plumbing**:
   - `CELLCTL_UBUS_FAULT` accepts comma-separated `max_write=N`, `eintr_every=K`,
     `rx_eintr_every=K`, `fragment=N`, `stall_conn=C`, `stall_after=M`. A per-child
     profile passed to
     the harness (e.g. a targeted TX stall from one test) wins over the
     process-global `CELLCTL_UBUS_FAULT`, so a single test can wedge one connection
     without perturbing a parallel suite;
   - broker spawn appends `libubus_testkit_fault.so` and exports the matching shim
     env only when a profile is set. The fault shim is appended for both brokers;
     it is effective for upstream and harmless for ubusd-rs's raw-syscall path;
   - client→broker fragmentation is implemented in `WireTap` with
     `TapPolicy { fragment_c2b: Option<usize> }`. The tap forwards client bytes to
     the broker in N-byte chunks with a flush per chunk, but the log keeps the
     originally-read chunk. Canonical transcripts therefore remain comparable
     across fault profiles while the real socket stream is fragmented for both
     brokers.

Gated profiles (`tools/ubus-fault-check.sh` — the FULL parity+golden corpus stays
green under each): `fragment=3` (symmetric — sits on the socket stream, hits both
brokers) and `eintr_every=3` (upstream-only EINTR retry; K=3 leaves 2/3 of writes
succeeding). `max_write=N` is **not** gated — probing (2026-07-11) showed `cap_iov`
is byte-correct (the old "lossy HELLO" note was wrong: at N above the largest frame
the full corpus is green, so the shim never loses or reorders bytes), but the
profile isn't corpus-safe for two reasons that are neither shim nor broker bugs:
N below the 8-byte frame header stalls upstream's *own* HELLO (an upstream
write-path floor), and at intermediate N the fan-out scenarios truncate because
capping writes slows the broker's teardown frames enough to race a peer's socket
close. It stays a hand-run probe via `CELLCTL_UBUS_FAULT=max_write=N`.

`rx_eintr_every=K` is likewise **not** gated (findings 2026-07-13): upstream's
edge-triggered `client_cb` answers a negative `recvmsg`/`read` with `goto out`, so
an injected EINTR that consumes a client's *final* pending read edge wedges that
connection until new bytes or EOF arrive — at K=3 the corpus fails en masse
(`hello_handshake` upstream arm included). That is a real (if unlikely) upstream
signal-timing hazard, not a shim bug, and rs is unaffected (raw rustix reads bypass
libc interposers). Hand-run via `CELLCTL_UBUS_FAULT=rx_eintr_every=K`.

The tx-stall shim and the rs write governor are **upstream-only / rs-only by
design** (per the user decision): the shim interposes upstream's libc writes; rs
gets the in-process governor seam. Both pin the *same* documented divergence
(upstream drops fan-out + keeps the connection; rs evicts at `MAX_TX_BUF_BYTES`)
so it is now asserted deterministically rather than probed under kernel-timing
luck (`slow_subscriber_does_not_wedge_broker`, both arms).

### P4.1 — ACL gate notes

`ubusd_acl` now runs upstream/rs/parity **and golden** arms (the `nss_spoof` shim
pins a fixed `testuser`/`testgroup` identity — §P4 1a). A denied named publish is
`INVALID_ARGUMENT` (2); denied access, subscribe, listen, and send are
`PERMISSION_DENIED` (6); a SUBSCRIBE to an existing-but-un-subscribable target is
masked as `NOT_FOUND` (4). ACL entries match either exactly or as a trailing-`*`
prefix, and a matching user **or** primary group is sufficient. Root bypasses the
registry. Root-unowned and malformed JSON files are skipped independently, so a
valid sibling still loads. LOOKUP and NOTIFY are ungated.

**obj-2 (`UBUS_SYSTEM_OBJECT_ACL`) INVOKE** (implemented in rs 2026-07-13): method
`"query"` replies `DATA{OBJID=2, DATA{seq:i32, acl:[per caller-owned named object ×
priv-bearing entry matching its path, key-sorted: {obj, user?, group?,
acl:<table>}]}}` then `STATUS(0)` — the priv (`"acl"`) table is captured at ACL-load
time through an order-preserving JSON decoder and re-encoded per json-c's blobmsg
mapping (`preserve_order` is off the table: it would drag std/indexmap into the
no_std production build). Any other method → `INVALID_COMMAND` (1). rs ACL **access**
parsing was aligned to upstream's blobmsg-policy semantics at the same time: an
access entry counts only when `methods`(ARRAY)/`tags`(ARRAY)/`acl`(TABLE) is present
with the correct type; a string `methods` is ignored; and methods-absent grants deny
all methods (rs previously allow-all'd).

**Credential refusal** (both brokers): a client whose SO_PEERCRED read fails, or
whose uid/gid has no passwd/group entry, is closed before HELLO (upstream
`ubusd_acl_init_client` → connection freed; rs `accept_pending`, Linux + no testing
`peer_uid_override`). The rs `Cred` still carries `user: None`/`group: None`
encoding + its unit tests: that encoding is now unreachable via a real socket accept
at this rev, but it is retained for the testing override path and non-Linux builds.

**SIGHUP** reloads ACLs and broadcasts `ubus.acl.sequence{sequence:i32}` to matching
listeners as a global-seq INVOKE; the sequence counter bumps only when the
`<dir>/*.json` glob found candidates, so a reload with an emptied dir retains the
previous grants and does not bump (upstream returns early on the empty glob) —
pinned in `tests/ubusd_lifecycle.rs`. Supplementary-gid matching remains deferred
(upstream has no `getgrouplist` at the pinned rev).

### P5 — Coverage completion: the corpus is a checklist

Wire surface × scenario status (■ covered, □ missing, ◪ rs-only in smoke.rs):

| Surface | Status | Notes / new scenarios |
|---|---|---|
| HELLO (unsolicited, redundant) | ■ | |
| PING | ■ | |
| LOOKUP exact / all / missing / non-aligned names | ■ | CLI wildcard list filtering pinned separately below |
| `list -v` signatures (OBJTYPE registry) | ■ | CLI cross-test pins object path + method signature |
| ADD_OBJECT (path, pathless, empty-signature reject) | ◪ | pathless is divergence #1 — golden exists once fixed; untyped and typed `""` register, LOOKUP of a type-valid empty path is INVALID_ARGUMENT, and a non-NUL-terminated ObjPath policy-drops to list-all |
| REMOVE_OBJECT (ok, not-owner, unknown, no-objid) | ■ | |
| INVOKE (round trip, args, libubox caller, CLI caller, libubox **server**) | ■ | `LibuboxHost` object answers in-tree invokes; handler status forwarded verbatim; libubus-side METHOD_NOT_FOUND (3) for unknown methods (vs the in-tree provider's INVALID_ARGUMENT); deferred reply completes after a gap; see §P5.2 |
| CLI arg/reply type sweep (json-c ↔ blobmsg) | ■ | `cli_call_type_sweep` pins int32/int64 boundary split, INT8 bools, DOUBLE for any decimal literal (2.5/-0.5/2.0), unicode/long strings, empty+nested tables/arrays, both directions (json-c collapses integral doubles, so double fields compare parsed-f64) |
| SUBSCRIBE / NOTIFY fan-out (in-tree **and** libubox subscriber/publisher) | ■ | fan-out type is divergence #3; `LibuboxHost` plays real subscriber (receives in-tree NOTIFY, forwards a subscriber ack) and real publisher (`ubus_notify` acked / timeout<0 NO_REPLY). Caught an rs divergence: the publisher ack echoes the request `hdr.peer` verbatim, not the publisher object id (invisible until a libubus subscriber sent NOTIFY with `hdr.peer=0`); §P5.2 |
| UNSUBSCRIBE + subscriber-disconnect notification to publisher | ■ | explicit UNSUBSCRIBE ack + Active=0; disconnect notification covered separately |
| NOTIFY with acks (`expect_replies`) | ■ | Subscribers ack plus routed subscriber reply; NO_REPLY uses int8 first-byte semantics: truthy suppresses the publisher ack, is stamped first in the fan-out, and is never forwarded on INVOKE |
| Event broadcast: SEND / `ubus listen`, `ubus.object.add`/`remove` builtins | ■ | register+send fan-out, prefix filtering, no-listener STATUS(0), object.add/remove on register/remove/disconnect (matrix, all 4 arms); rs smoke socket-level; CLI `listen`+`send` arm; **libubox event roles** both directions (`LibuboxHost` listener receives in-tree `send`; libubus `send_event` reaches in-tree listener); §P5.2 |
| MONITOR | ■ | full mirror protocol implemented in rs and pinned byte-for-byte (registration lifecycle + per-monitor seq reset + self-ack mirror ordering + inbound-frame INVALID_COMMAND; 3 matrix scenarios ×4 arms, rs smokes incl. slow-monitor eviction, CLI `ubus monitor` arm); root gate before method lookup; see §P5.1 |
| ACL: deny ADD_OBJECT / deny invoke | ■ | `ubusd_acl` runs upstream/rs/parity with the P4 peercred shim; rs now implements the gate too. |
| ACL: allow via loaded ACL file | ■ | `stat_spoof.c` reports userland ACL JSON as root-owned so both `ubusd -A <dir>` and `ubusd-rs -A <dir>` load it. These are parity-only: forwarded transcripts contain a machine-specific username, so no portable golden is recorded. |
| SCM_RIGHTS fd passing (in-tree + libubox roles + edge cases) | ■ | `ubusd_fd_passing` uses a direct-harness upstream/rs pair (WireTap cannot carry cmsgs): a pipe round-trip proves forwarding on INVOKE and the owner's STATUS reply, while unroutable, ACL-denied, and non-forwarding paths close the fd. Now also: libubus `invoke_with_fd` (first caller ever) relays to an in-tree owner; a libubus handler's `ubus_request_set_fd` reply rides the terminal STATUS to an in-tree caller; an fd on NOTIFY is **dropped** (upstream closes fds at receive for every type except STATUS/INVOKE) so the fan-out arrives bare and the broker closes its copy; two fds in one SCM_RIGHTS cmsg truncate to fd[0] (one-slot recvmsg buffer). Descriptor identity is intentionally not byte-compared. |
| Broker lifecycle: SIGTERM/SIGINT/SIGHUP, socket mode | ■ | `tests/ubusd_lifecycle.rs` (direct-harness 2-arm): SIGTERM/SIGINT exit 0 + unlink socket + client EOF (rs gained a wake-pipe; it previously left the socket behind and died by default disposition), socket mode 0666, SIGHUP ACL-reload sequence-event byte-equal across arms + emptied-dir grant retention; §P4.1 |
| Concurrency: multi-client register/invoke/subscribe churn | ■ | `tests/ubusd_concurrency.rs` (direct-harness 2-arm, no WireTap): 4 workers × 25 tag-checked echo invokes (reply routing under interleave) + subscribe/unsubscribe churn against siblings, exact survivor-set oracle; green 20× under `--test-threads=8` |
| Daemon ubus object end-to-end (real `build_object`) | ■ | `tests/daemon_ubus.rs` (2-arm, real CLI, un-`#[ignore]`d): exact 16-method `list -v` signature, ping/modems_list/metrics_snapshot/cell_history round trips against an empty-modem production object, exact CLI error pins, in-tree client pass; a broker-free test pins the shipped rpcd ACL method lists ⊆ the real method table (catches renames breaking LuCI); a derived-`-A`-grant scenario exercises granted vs denied |
| Disconnect cleanup: owner drop → LOOKUP NOT_FOUND, subscribers informed | ■ | `disconnect_cascades_into_lookup_and_subscribers` + object.remove-on-disconnect |
| Malformed / oversized / truncated frames | ■ | malformed version and oversized declared length matrixed, including the 1 MiB boundary: attr_len ≤ `UBUS_MAX_MSGLEN` is accepted (PING echoes a full 1 MiB frame) and closed above; truncated remains rs-internal liveness coverage; broad robustness via the P6 fuzzer |
| Backpressure / slow subscriber | ■ | `slow_subscriber_does_not_wedge_broker` matrixes the common no-wedge invariant (publisher + others stay live) AND the shed divergence, now pinned deterministically: upstream via the tx-stall shim (drops fan-out, keeps the connection), rs via a never-reading subscriber (evicts at `MAX_TX_BUF_BYTES`). The exact eviction point (delivered == governor budget) lives in `slow_subscriber_evicted_when_tx_buf_caps` (smoke.rs, write-governor seam) |
| Status-code surface (each `UBUS_STATUS_*` at least once) | ■ | The error-path ladder is matrixed end-to-end: missing/unknown/foreign attr ladders for INVOKE / SUBSCRIBE / UNSUBSCRIBE / NOTIFY, event-object INVALID_COMMAND, and METHOD_NOT_FOUND on the monitor object |
| CLI verbs: list, call, error path, listen/send, `-S`/`-m`/`-M` | ■ | includes `list -v` signatures, wildcard list filtering, the `ubus listen`+`send` event round-trip, `wait_for` (blocks/preregistered/timeout), `subscribe`, `monitor`, `-S` compact single-line output (and its suppression of `list -v` signatures), and the `-m <type>` / `-M r`/`t` monitor filters |

### P5.1 — MONITOR wire notes (probed 2026-07-13)

- Registration is `INVOKE` on object 3 with method `add` or `remove`. The root gate
  runs before method lookup: non-root `add`, `remove`, and unknown methods all return
  PERMISSION_DENIED; root plus an unknown method returns METHOD_NOT_FOUND.
- Each mirrored frame is a `Monitor` frame with a per-monitor sequence starting at 1
  (and reset on re-add), `hdr.peer = 0`, and envelope attributes in this order:
  CLIENT, PEER, SEQ, TYPE, SEND, DATA. SEND is int8; DATA is the mirrored envelope's
  inner attribute stream.
- The inbound hook runs before dispatch for every type, including MONITOR garbage.
  The outbound hook runs at send time and skips Monitor-type frames. Registration
  precedes the ack send, so a monitor's first mirror is its own add-ack and arrives
  before that ack. There is no self-suppression.
- An inbound client MONITOR frame returns INVALID_COMMAND. Canon uses an id-3 sentinel;
  replay accepts the causality rule that a mirror of HELLO pre-connects the causal
  connection.

### P5.2 — Real-libubus multi-role notes (2026-07-13)

Until now real libubus only ever played invoke-client (`LibuboxClient`). The
`LibuboxHost` fixture (`ubus/testkit/src/libubox_host.rs`, built on the
`libubox-sys` server-role FFI) lets real libubus play **object server, subscriber,
publisher, and event listener/sender** against either broker, so the (seq,peer)-
matching divergence class that only real libubus catches is now exercised across
every role — nine 4-arm scenarios in `ubusd_handshake` plus four fd scenarios.

Design + hazards:
- **No uloop.** libubus's uloop is process-global; two fixtures pumping it would
  race parallel tests. `LibuboxHost` runs a dedicated thread that manually
  `poll(ctx->sock.fd)` → `cellctl_ubus_handle_event`, and every libubus call runs
  on that thread via a command channel (`ubus_context` is not `Sync`). Handles are
  `!Send` tokens only the host thread dereferences.
- **Process-global request buffer.** libubus builds *every* outgoing request in one
  hidden `struct blob_buf b` (`libubus.c:43`), so multiple host threads (or the
  existing `LibuboxClient`) corrupt each other's frames — a fresh `add_object`'s
  follow-up `lookup` went out clobbered and came back `NOT_FOUND` under load. A
  process-global `LIBUBUS_GLOBAL` mutex serializes every libubus-touching operation
  (host commands, inbound dispatch, and the client's sync invokes). Safe to hold
  across a sync notify/invoke wait because every scenario pairs **one** libubus
  fixture with in-tree counterparts, which never take the lock.
- **DATA-less invokes.** Real libubus rejects any inbound invoke without a `DATA`
  attr with `INVALID_ARGUMENT` *before* the handler runs (`ubus_process_invoke`), so
  a NOTIFY fan-out to a libubus subscriber must carry at least an empty table —
  which `ubus_notify` itself always attaches; the raw in-tree publisher scenarios
  do too.
- **Probed behaviors pinned:** a libubus object answers an unknown method with
  `METHOD_NOT_FOUND` (3) — distinct from the in-tree provider's INVALID_ARGUMENT (2);
  handler status is forwarded verbatim; a `notify(timeout<0)` fan-out stamps
  `NO_REPLY` int8 first, a `notify(timeout≥0)` fan-out omits it and collects
  subscriber acks; the publisher ack echoes the request `hdr.peer` (the rs
  divergence this class caught).

**Parallel-soak result (uloop-race detector):** the strict handshake matrix run
5× concurrently, 4 rounds (20 total), showed **zero** failures in any libubox_ role
scenario. The only flake observed under that pathological load is the pre-existing
`disconnect_cascades_into_lookup_and_subscribers` golden (~2/20), whose canonical id
numbering derives from cross-connection accept order (§P2) and is inherently
load-sensitive — which is exactly why `tools/ubus-record.sh` records
single-threaded. Not a regression from the libubus work.

### P6 — Differential fuzzing (deterministic, in-tree)

- Grammar-aware frame generator (seeded PRNG, proptest or hand-rolled): header-valid
  frames with arbitrary type/seq/peer and structurally-valid-then-corrupted TLV
  payloads (corruption position/kind driven by the seed).
- Drive **both brokers with identical byte sequences** (1–2 connections), oracle:
  canonical response transcripts equal AND liveness equivalence (both alive, or both
  closed the peer).
- Bounded corpus in normal `cargo test` (e.g. 256 seeds, seconds), a `--ignored
  fuzz_long` for soak runs, and `ubus/testkit/corpus/*.bin` checked-in regressions:
  every divergence the fuzzer ever finds becomes a named regression case (per the
  bugs-need-tests rule).
- No `Date`/randomness leaks: seeds are literals or env-provided; failures print the
  seed + input hex for exact reproduction.

**Landed — scope correction (2026-07-11).** The generator, driver, per-connection
canonicalizer, tolerant response oracle, corpus mechanism, and soak all shipped
(`ubus/testkit/tests/differential_fuzz.rs`). But the "canonical response transcripts
equal" oracle proved to be the wrong gate for arbitrary inputs: probing showed
`ubusd-rs` diverges from upstream on the **majority** of arbitrary/stateless frames
across many message types (e.g. rs answers a garbage `UNSUBSCRIBE` with `STATUS(0)`
where upstream returns `INVALID_ARGUMENT`). This is expected — `ubusd-rs` is
deliberately *not* a full libubus port (`CLAUDE.md`); it speaks cellctl's subset and
makes its own reasonable choices on the long tail. Byte-for-byte response parity is
the contract for the **exercised** protocol paths (which the §1 matrix pins), not for
arbitrary fuzz frames. So the fuzzer's always-on gate is **robustness** — the
achievable differential invariant: neither broker may crash, hang, or wedge on any
input (both must still answer a fresh PING). Response parity moved to
`differential_fuzz_corpus` (tolerant oracle: rs may strict-close where upstream
returns an error status — its documented malformed-input close path — but any other
response difference, or rs being *more* lenient, fails) and an `#[ignore]`d
`differential_fuzz_parity_explore` triage sweep. A divergence triaged as a real rs bug
is fixed and captured as a `corpus/*.bin` regression; an accepted scope difference is
left to the survey.

### P7 — One fixture, honest reporting

- Scenario plumbing consolidates on `CompatScenario`; `broker_matrix!` remains only
  for transport-level tests. One skip helper, one strictness knob, one canonicalizer.
- `tools/compat-report.sh`: runs the corpus with `--format json`, prints the
  scenario × arm (upstream / rs / golden / fault-profiles) matrix with
  pass / fail / **skip** as first-class outcomes. Pre-commit stays pass/fail; the
  report is for humans deciding whether coverage actually ran.
- Hygiene: test sockets already go to `temp_dir()`; the stray `sock-test.*`
  directory in the repo root predates this and should be deleted; nothing may create
  sockets in CWD.

### P8 — Determinism & parallel execution

Follow-up hardening that made the corpus deterministic under contention and
dropped the defensive `--test-threads=1`:

- **Readiness barriers, not sleeps.** `cli_listen_receives_sent_event` fronts the
  `ubus listen` child with a `WireTap` it owns and waits (deadline loop) until the
  tap observes the `register` INVOKE on the event object *and* the broker's STATUS
  reply — the listener is then provably registered. Stdout is harvested on a worker
  thread so the event line is read the instant it lands (no post-send sleep); the
  child is killed by saved PID after. Both 400 ms sleeps are gone.
- **Loud quiescence.** `WireTap::wait_quiescent` returns the still-open connections
  on timeout instead of silently truncating; `compat.rs` and the fuzzer driver fail
  the arm with per-connection pending state. The cap rose 1 s → 5 s but early-returns
  on EOF, so green runs pay nothing. This turns any "body dropped a connection before
  reading the broker-minted teardown frames" race into a hard, diagnosable failure.
- **Contention-tolerant deadlines** (cost paid only on failure): broker bind
  500 ms → 5 s, `recv_until`/`recv_within` 2 s → 5 s, golden-replay `STEP_TIMEOUT`
  2 s → 5 s. The owner-thread join stays at 5 s.
- **Parallel by default.** The harness was already parallel-safe (per-invocation
  unique sockets, per-child `Command::env` LD_PRELOAD, no process-global `set_var`,
  read-only build-time shims), so `--test-threads=1` was purely defensive and is
  dropped from `tools/ubus-compat-hook.sh`, `tools/ubus-fault-check.sh`, and the CI
  CLI/ACL steps (~10× wall-clock). **Kept serial on purpose:** `tools/ubus-record.sh`
  (golden byte-capture — determinism over speed, and canonical id numbering is
  arrival-order sensitive) and `tools/compat-report.sh` (it parses per-test
  `--nocapture` stdout, which parallel tests would interleave and corrupt).
- Validated: strict matrix parallel ×5; matrix + full workspace tests running
  simultaneously ×3 (the exact contention that flaked before); CLI suite ×5; fuzzer
  + smoke concurrent ×3 — all green.

## 4. Explicitly rejected

- **A scenario DSL / data-driven test definitions.** Bodies stay plain Rust against
  `CompatScenario`; goldens are keyed by test name. A DSL adds a layer without adding
  an oracle.
- **Per-scenario normalization escape hatches.** Divergence is fixed in ubusd-rs or
  in the canonicalizer, never papered over per test.
- **`unshare -r` instead of LD_PRELOAD.** Already tried; SO_PEERCRED translation
  quirks park reads in poll. The shim family is the chosen mechanism.
- **Testing only through in-process `broker::Broker::poll_once`.** The spawned-binary
  arm stays canonical (it is what ships and what the CLI talks to); bindeps removes
  its staleness cost. In-process stays for rs-internal smoke tests.

## 5. Phasing (each phase lands green and independently useful)

1. **Strictness** (P1): skip helper + `CELLCTL_UBUS_COMPAT=require` + inconsistent-
   build hard errors + bindeps + pre-commit wiring. Kills the false-confidence class
   first — everything later is trustworthy only after this.
2. **Tap-everywhere + canonicalizer** (P2): `CompatScenario`, migrate the existing
   corpus, cross-broker transcript diff on by default. Fix the three known rs
   divergences this surfaces (each with rs smoke-test updates).
3. **Goldens** (P3): recorder, replay VM, `_golden` arm, golden re-validation in the
   `_upstream` arm, goldens checked in for the whole corpus.
4. **Shim family + ACL + fault profiles** (P4): `peercred.c` env config + SEQ +
   stat-spoof, `fault.c`, `TapPolicy` fragmentation, ACL scenarios, fault-profile
   runs of the corpus.
5. **Coverage completion** (P5): the □ rows, incl. CLI `listen`/`send`/`subscribe`
   arms and matrixed malformed-input behavior.
6. **Fuzz + report + CI** (P6/P7): differential fuzzer + corpus, `compat-report.sh`,
   and a GitHub Actions workflow — docker-build `.dep` (cache keyed on the Dockerfile
   hash), then the strict corpus; plus a scheduled non-blocking job building upstream
   `master` to detect drift ahead of a deliberate rev bump.

## 6. Risks / open decisions

- **Canonicalizer completeness** is the load-bearing risk: a missed id-bearing field
  produces flaky diffs. Mitigation: id-free scenarios stay raw-byte-exact (stronger
  and simple); id rewriting is introduced per attr kind with targeted tests of the
  canonicalizer itself against captured upstream transcripts.
- **Golden brittleness across rev bumps** is intentional: a rev bump must regenerate
  and re-review goldens — that diff *is* the upstream-drift review.
- **NOTIFY→INVOKE rewrite in ubusd-rs** changes observable rs behavior; in-tree
  subscribers (cellctl daemon side) must be checked for assumptions about
  `MsgType::Notify` before phase 2 flips it.
- **`statx`/glibc symbol coverage** for the ACL stat-spoof — RESOLVED (P8, §P4):
  `nm -D .dep/bin/ubusd` shows the ownership check goes through `__xstat`, which the
  shim interposes (with `stat`/`lstat`/`statx`/the `64`/`at`/`l` variants covered
  defensively). The allow-via-file arms are live and pass; a regression-bite
  (prefix neutered) confirms the shim is load-bearing.
- **Fault-profile runtime cost**: parallel-by-default runners make this a non-issue
  for the gated profiles (`fragment=3`, `eintr_every=3` run the parity+golden subset
  in <0.5 s each). `max_write` stays a hand-run probe (§P4).
