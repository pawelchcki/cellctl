# mediatek — project guidelines

> A `no_std`, `no_libc` Rust port of the read-only subset of
> [bkerler/mtkclient](https://github.com/bkerler/mtkclient), targeting
> the FM350-GL modem. ~40 KB statically-linked aarch64 binary, runs
> directly on OpenWrt routers via syscalls.

## Doctrine

### 1. `no_std` is non-negotiable

The crate is `#![no_std]` and that applies **transitively, in every
binary**. Reject any dependency, build configuration, or shortcut that
drags `std` into the final artifact. There are no convenience exceptions.

#### Why it matters

- **Binary size.** Std drags in panic/eh/io/fmt machinery we never
  use. (Precedent: in a prior port of this code, dropping `lexopt` —
  the only std-puller — cut the production binary from ~356 KB to
  ~40 KB.)
- **Target reach.** The bin builds for `aarch64-unknown-linux-none` —
  a target with no std rlib at all. The moment a dep references a std
  symbol, the build breaks. That's the feature, not the bug.
- **Predictability.** Std hides many decisions (allocator choice, panic
  strategy, libc linkage, TLS init). On `linux-none` we make every one
  of those decisions explicitly, in code we can grep.

#### Banned

| Crate / pattern | Why | Replacement |
|---|---|---|
| `lexopt` 0.3 | unconditional `use std::{...}` at top of `lib.rs` | inline `src/argparse.rs` (~140 lines, no_std) |
| `nix` (any version) | bound to std + libc | `rustix` with `linux_raw` backend |
| `nusb`, `usbfs`, `usbfs-sys` | std-bound public API; need `nix` or `std::io::Error` | hand-rolled `transport/usbfs.rs` using `rustix::ioctl` + `linux-raw-sys::ioctl` constants |
| `thiserror` with default features | `std` feature on by default | `default-features = false` |
| `println!` / `eprintln!` / `format!` | std macros, drag in `std::io` | `nolibc_rt::println!` / `eprintln!` (workspace `nolibc-rt` crate) writing via `rustix::io::write` |
| `std::process::exit` | obvious | `origin::program::exit` |

#### Allowed std exceptions

- `tests/*.rs` and `[dev-dependencies]`. The cargo test harness is
  unavoidably std-hosted. Production code paths called from tests must
  still build under `no_std`.
- The `feature = "testing"` gate. Mock transports and test fixtures
  use `std` to load files via `std::fs` — fine, they never ship.

### 2. `no_libc` for the production binary

The bin target (`aarch64-unknown-linux-none`) has no automatic libc
linkage. Every libc symbol that lands in the binary is a deliberate
decision recorded in `build.rs`. Currently: zero. Every candidate was
rejected:

| Candidate | Verdict | Reason |
|---|---|---|
| `malloc`/`free` | rejected | musl's allocator needs TLS + lock init that only `__libc_start_main` performs. We use `origin`'s `_start`, not `__libc_start_main`. Replaced by `rustix_dlmalloc::GlobalDlmalloc` (mmap-backed, `rustix-futex-sync` lock), supplied by the workspace `nolibc-rt` crate. |
| `__errno_location` | rejected | Returns `&TLS_errno` — same TLS-init problem. Avoided entirely by routing every syscall through `rustix`, which returns `Result<T, rustix::io::Errno>` with no errno-TLS access. |
| `ioctl` | rejected | `rustix::ioctl::ioctl` against `linux-raw-sys` constants is a clean no-libc replacement. |
| `abort` | rejected | `origin::program::exit(102)` does the same with no libc. |

If you ever want to pull a libc symbol in, do it in `build.rs` with the
audit comment that explains why no replacement was acceptable.

### 3. One CLI

A single binary, `mediatek`, exposes every read-only subcommand. No
separate "stub" or "minimal" binaries — divergence is debt. If a new
operating mode is needed, add a subcommand.

### 4. Wire format is anchored to mtkclient

The BROM protocol layer mirrors mtkclient's `Preloader.*` methods
byte-for-byte. In a prior port, four real divergences from mtkclient
(target_config bit layout, SBC/DAA bit swap, hw_sw_ver missing status
read, `0xfe`/`0xff` no-echo opcodes) were caught only by byte-replay
against captured USB traces — re-establishing that harness with real
hardware captures is the M2 deliverable. Until then, the only safety
net is `tests/upstream_compat.rs`, which synthesises the wire bytes
from parsed mtkclient log values; both sides drift together if the
framing assumption is wrong, so an opcode addition is incomplete
without a real capture.

## Build

```bash
# Production: linux-none, no libc, ~40 KB static aarch64 binary.
cargo build-mediatek

# Tests: host target with std. The `testing` feature gates the
# integration tests that import the lib (mock transports, fixture loaders).
cargo test --no-default-features --features testing

# Lint: both feature configs must pass.
cargo clippy --all-targets --no-default-features --features testing -- -D warnings
cargo build-mediatek                          # also runs nightly with build-std
```

`cargo build-mediatek` is an alias defined in the workspace root's
`.cargo/config.toml` (sibling `build-cellctl` exists too). It handles
the `-Z build-std=core,alloc -Z json-target-spec --target
./aarch64-unknown-linux-none.json` incantation.

## Verify

The fastest check that no std slipped in:

```bash
cargo tree --no-default-features --features "linux-usbfs,bin" \
    | grep -iE "lexopt|^std$"
# Expected: nothing. `lexopt` is the historical std-puller to watch for.
```

Stronger: the lib must compile against `aarch64-unknown-linux-none`.
Any std reference fails the build with a name-and-shame error.

```bash
cargo +nightly -Z build-std=core,alloc -Z json-target-spec \
    build --release --lib \
    --target ../aarch64-unknown-linux-none.json \
    --no-default-features --features "linux-usbfs" \
    -p mediatek
```

Strongest: the full bin builds and runs on the router.

```bash
cargo build-mediatek
scp -O ../target/aarch64-unknown-linux-none/release/mediatek \
    root@192.168.1.1:/tmp/mediatek
ssh root@192.168.1.1 '/tmp/mediatek --help'
```

## Dependency philosophy

- Every direct dependency must be auditable. No `default-features`; opt
  in to exactly what we use.
- Prefer `rustix` over `nix` (no_std + linux_raw backend).
- Prefer `linux-raw-sys` over hand-derived ioctl constants.
- Prefer vendoring a 30-line module over pulling a 3000-line crate
  whose stated purpose is wider than ours.

## Future work

- **Promote the build to use `panic = "immediate-abort"` in core.**
  Cuts another few KB by eliminating the unwind paths in `core` itself.
  Requires a recent nightly and the right `-Cpanic=` flag.

- **Add a `socid` subcommand.** mtkclient has it; we have the wrapper
  in `brom/ext.rs::soc_id`; just need to wire it up in `cli/`.

- **Capture real wire fixtures.** Stand up the `usbmon_replay.rs`
  harness (M2) and land a captured-byte fixture for each opcode the
  crate supports. Until then `upstream_compat.rs` is the only check,
  and it can't catch framing drift.
