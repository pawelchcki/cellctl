# Plan: Extract AT layer into workspace crates

> **Archived 2026-04-27.** Most of this plan landed across PRs #23 and #24
> (the workspace split, `Telemetry`/`Clock`/`DumpSink` seams, URC dispatch,
> recording/replay transports, and `cellctl dump`). The dump wire-format
> spec was hoisted into `at-engine/src/dump.rs` and
> `src/cli/subcommands/dump.rs`. Live invariants now live in
> `at-engine/src/*` doc comments and in `CLAUDE.md`.
>
> **Items not landed:** the proposed reader-thread + line-classifier
> reshape never happened — the engine is still synchronous polling; and
> `Session::transport_mut` (the `#[cfg(any(test, feature = "testing"))]`
> escape hatch) still exists in `at-engine/src/session.rs`. Both can stay
> deferred; the synchronous engine is fine for the FM350 use case.
>
> Preserved for archaeology only — do not edit.

**Original status:** Proposed. No code written yet.
**Author context:** Discussed in chat 2026-04-26 while reviewing PR #21 (`collector/metrics-iter1`).
**Audience:** A future Claude instance (or human) picking this up cold. All required context is below — do not assume the originating chat is available.

---

## Why this exists

Today the AT layer (parser, per-command codecs, session/framing engine) lives inside the single `cellctl` crate. Two motivations to split it out:

1. **Reusable boundary.** `src/at/` is pure parsing/encoding with no dependency on `crate::observe`, `crate::telemetry`, or `crate::platform`. The CI guard `grep -rE "use (crate::)?telemetry::" src/at src/engine src/platform` already enforces that boundary. The code is already shaped like a library; pulling it into one is mechanical.
2. **Test ergonomics.** The current `bin` / `testing` feature dance (`required-features = ["bin"]` on `[[bin]]`, panic-handler / libc-link gated, `cargo test --no-default-features --features testing`) exists because the binary owns `panic_impl` and conflicts with `std`-hosted integration tests. A separate library crate has none of that — it just runs `cargo test` like any normal Rust library. This extraction removes the feature-flag complexity from a thousand lines of code.

Secondary benefit: `at-codec` could plausibly be published later as the "typed 3GPP TS 27.007 commands" crate the Rust ecosystem doesn't currently have. Don't bake that in now — keep it an in-repo workspace member.

## Why NOT to do this

- If `cellctl` stays single-modem (FM350 only) forever, the split is overhead with no payoff. Reuse is the main argument; without a second consumer it's purely about test ergonomics.
- `CLAUDE.md` describes the single-crate layout as "what's currently scaffolded" — not a hard rule, but reviewers may push back. Frame the PR around the test-ergonomics win, not speculative reuse.

## Constraints inherited from `CLAUDE.md`

Do not violate these — they are load-bearing decisions, not preferences:

- **Stay `no_std` + `alloc` + `libc_alloc`.** Both new crates must be `#![no_std]` with `extern crate alloc`. Do not propose dropping `no_std`. Reasoning: musl `std` not trusted, OpenWrt flash-constrained.
- **Telemetry boundary.** `src/at` and `src/engine` MUST NOT `use crate::telemetry::*`. The new crates must not depend on a `cellctl::telemetry` module either; telemetry is injected at the seam via the `Telemetry` trait (see "Scope" below). The post-extraction CI guard list also covers `src/collector` (added on PR #21) — the new crates must not pull `cellctl::telemetry` indirectly through a collector path either.
- **License: Apache-2.0.** Both new crates inherit.
- **The `[bin]` cargo feature** that gates the panic handler / libc link / `rust_eh_personality` stub stays in the `cellctl` binary crate. The new library crates have no such feature.

## Current relevant state

Numbers as of `af46273` on `collector/metrics-iter1` (current PR #21 HEAD; CsvFields and silent-failure cleanup both included):

- `src/at/parser.rs` — 392 lines, shared parsing primitives. Exposes `CsvFields` and `body_after` (both move with the codec extraction). Zero telemetry refs.
- `src/at/command.rs` — 219 lines. Defines `AtCommand` trait, `CommandMeta`, `DecodeErr`, `EncodeErr`, `Exclusivity`, `PreconditionMask`, `ScheduleHint`. Zero telemetry refs.
- `src/at/commands/` contains 27 codec modules at PR #21 HEAD: cchc, ccho, ceer, cereg, cesq, cfun, cgact, cgcontrdp, cgdcont, cgla, cgpaddr, cmgl, cops, cpin, cpms, crsm, cscon, csq, ecainfo, edmfapp_6_4, edmfapp_6_6, eiaapn, elatency, erejinfo, ethermal, gtdualsim, raw. Most are real codecs; a handful (`raw`, stubs) are placeholders. Zero telemetry refs across all of them.
- `src/at/urc.rs` — 1-line stub. URC dispatch does NOT exist yet.
- `src/engine/session.rs` — 404 lines. `Session::dispatch` and `round_trip`. Five `crate::metric_counter!` call sites — all in this file, all in `Session::dispatch` / `emit_error_metric`. Grep confirms.
- `src/engine/{state,transport,retry,mod}.rs` — small (≤60 lines each). Zero telemetry refs.

Key existing types worth knowing:
- `engine::session::Session<T: Transport>` — synchronous, request/response only, owns `transport.read()` exclusively during `round_trip`. No URC support.
- `engine::session::final_result_code(&[u8]) -> Option<FinalMatch>` — the OK/ERROR/+CME ERROR scanner. Has a subtlety check (test `final_result_code_ignores_substring_match`) so URC bodies containing `OK` don't false-terminate.
- `engine::transport::Transport` trait — the I/O seam. `WouldBlock` semantics described in `round_trip` comments.
- `engine::state::ModemState` + `at::command::PreconditionMask` — bitflag-based precondition gating.

## Prerequisites

PR #21 (`collector/metrics-iter1`) must merge to `main` before this work begins. The codec inventory and `CsvFields` parser helper this plan moves are introduced by PR #21; without it, the move has nothing meaningful to extract. Re-validate this plan against `main` after the merge. PR #21 also has unresolved test-plan items (on-router parity + e2e deployment) — don't stack on top of an unvalidated #21.

## Scope

One PR, but structured as a sequence of internal commits — mechanical file moves, then telemetry seam, then URC + dump infrastructure — so reviewers can read the diff in stages. Don't squash on merge.

**Goal:** Move parser/codecs and framing/session into workspace library crates, inject telemetry at a seam, add real URC dispatch, and stand up recording/replay infrastructure for AT communication dumps.

**Scope:**
- Workspace already exists; **add `at-codec/` and `at-engine/` as new sibling members** alongside `mediatek/` and `nolibc-rt/` — matching existing convention. Update root `Cargo.toml`'s `[workspace] members` accordingly. Do *not* introduce a `crates/` subdirectory; that breaks layout consistency.
- Create `at-codec/`: move `src/at/{parser,command,commands,urc}.rs` and the `mod.rs` shape into `lib.rs`. Apache-2.0, `#![no_std]` + `extern crate alloc`, edition 2021. Verify minimal deps (`thiserror`, `heapless`, `bitflags` only; no `nom`/`time`/`log`/`rustix`/`libc_alloc`/`reqwless`/`serde_json`/`embedded-*`).
- Create `at-engine/`: move `src/engine/{session,state,transport,retry,mod}.rs`. Depends on `at-codec`. `#![no_std]` + `extern crate alloc`.
- Replace the 5 `crate::metric_counter!` sites in `session.rs` with calls through a `Telemetry` trait:
  ```rust
  pub trait Telemetry {
      fn counter(&self, name: &'static str, n: i64, tags: &[(&'static str, &str)]);
  }
  impl Telemetry for () { fn counter(&self, _: &'static str, _: i64, _: &[(&'static str, &str)]) {} }
  ```
  Wire as `Session<T: Transport, M: Telemetry = ()>`. `cellctl` provides one impl backed by `observe::*` macros and passes it to `Session::new`.
- Add a `DumpSink` trait separately from `Telemetry`: `fn record(&self, dir: Direction, bytes: &[u8])` and `fn snapshot_on_error(&self, ctx: ErrCtx)`. Default `impl DumpSink for ()`. Wire as `Session<T, M, D: DumpSink = ()>` (or via decorator — see next bullet; pick one and stick with it).
- Add `RecordingTransport<T: Transport, S: DumpSink>` decorator and `ReplayTransport` (under `at-engine` `[dev-dependencies]` or behind a non-default `replay` feature). Verify `Transport` remains object-safe / decorator-friendly — the URC reader-thread refactor must not add associated types or generic parameters that break wrapping.
- Implement URC dispatch: reader-thread + line classifier + URC bus + in-flight slot. Key shape:
  ```
  reader thread/task → line classifier → {URC bus, in-flight slot}
  Session::dispatch    → write command, wait on slot's oneshot
  ```
  Move `final_result_code` from buffer-rescan to per-line check inside the classifier (preserving the substring-match invariant from `final_result_code_ignores_substring_match` at `session.rs:394`). `MAX_RESPONSE_BYTES` cap moves to the in-flight slot. URC handler registry: `heapless::Vec<(&'static [u8] /* prefix */, fn(&[u8])), N>` — no `dyn`, no extra alloc. Don't preemptively box.
- Reconsider `Session::transport_mut` (the `#[cfg(any(test, feature = "testing"))]` test escape hatch): once the reader owns `transport.read()`, exposing the transport mutably is a hazard. Replace with a "inject bytes into the line classifier" test seam.
- Re-export from `cellctl::at` and `cellctl::engine` (`pub use at_codec::*;` / `pub use at_engine::*;`) so existing `crate::at::commands::cesq::Cesq` and `crate::engine::session::Session` paths in `src/collector/` (the heaviest at-codec consumer — ~17 distinct `crate::at::commands::*` import paths from `sweep.rs` / `emit.rs`) and elsewhere keep resolving without rewrite.
- Update `.pre-commit-config.yaml`: `cargo test` and both `cargo clippy` invocations need `--workspace` (or parallel `-p at-codec` / `-p at-engine` invocations); the import-boundary `grep` list updates to `at-codec/src at-engine/src src/platform src/collector` (`src/at` and `src/engine` no longer exist at that path; `src/collector` was added on PR #21 and stays in the guard list).
- Add a `cellctl dump` host subcommand (`cut`, `grep`, `redact`) that operates on the line-oriented dump format. Lives in `cellctl` binary; depends on `at-codec` for prefix recognition and `at-engine` for `final_result_code` / classifier logic. Land in the same PR.

**Acceptance:**
- `cargo build` (default features) clean from workspace root.
- `cargo test --workspace` clean — and crucially, `cargo test -p at-codec` and `cargo test -p at-engine` both run with **no** `--no-default-features --features testing` dance. If either requires those flags, something is wrong.
- `grep -rE "use (crate::)?telemetry::" at-codec/src at-engine/src src/platform src/collector` returns empty.
- Minimal-deps invariant: `cargo tree -p at-codec` shows only `thiserror`, `heapless`, `bitflags` + transitive. If anything else appears, fix before merge.
- New tests that could not be written before this PR:
  - URC delivery while no command is in flight.
  - URC delivery interleaved with a command response (URC arriving between info-line and OK).
  - Replay-fixture-driven session test reading bytes from a recorded dump.
  - `DumpSink::snapshot_on_error` fires on `DecodeErr` and on a timeout, with the buffered window included.
- Existing `cellctl` tests still pass — only re-export shims may be needed.

**Things that look easy but aren't, watch for:**
- The `cfg(test)` modules inside `commands/*.rs` use `super::*` and `crate::at::command::DecodeErr`. After the move, `crate::` resolves to `at_codec::` for files inside the new crate — should "just work" but verify all unit tests still compile.
- The `testing` feature is referenced in `cellctl` for the bin/test split. `at-codec`/`at-engine` do not need a `testing` feature unless one of the codecs has `#[cfg(feature = "testing")]` blocks (unlikely — verify with grep).
- Tag values stay `&str` (zero-alloc, lifetime-bound to the call site). Current `metric_counter!` invocations in `session.rs` use `cmd = C::META.name()` which is `&'static str`, so `&str` works in the `Telemetry` trait. Don't widen prematurely.
- Workspace members inherit `panic = "abort"` from root profiles. `at-codec`/`at-engine` tests run with abort semantics — a panic in a test aborts the runner rather than unwinding. Probably non-issue, but flag it.
- Root-level git-pinned deps (e.g. `reqwless` `tag = "aes256-sha384-v1"`) stay in `cellctl`'s manifest; the new crates do not need them.

## Dumps & fixtures

Communication dumps (record both directions of AT traffic, replay as fixtures, triage tooling, capture on unexpected events) are a first-class concern in this extraction. They shape the at-engine API, so the seam is designed at the same time the file moves happen.

- **Recording is a transport-level concern.** A `RecordingTransport<T: Transport, S: DumpSink>` decorator lives in `at-engine`, alongside `Transport`. Tees every read/write to the sink. No alloc per byte — write into a buffer the sink owns.
- **Replay is also transport-level.** A `ReplayTransport` in `at-engine` reads bytes from a dump file and surfaces them through `Transport::read`; writes are matched against expected TX or recorded as deltas. Becomes the fixture engine for engine-level tests AND for codec integration tests that want a realistic byte stream rather than hand-rolled `b"\r\nOK\r\n"` literals.
- **Per-command parser fixtures stay in at-codec.** Each `commands/*.rs` already has `#[cfg(test)] mod tests` — those use byte-literal inputs and stay that way. Dump replay is for engine-level tests, not unit tests of decoders.
- **Cut / triage tooling is a host binary.** `cellctl dump cut|grep|redact` operates on dump files. Lives in `cellctl` (binary crate); depends on `at-codec` for prefix recognition and `at-engine` for `final_result_code` / classifier logic. Don't make a third workspace crate yet — wait for a second consumer.
- **Unexpected-event capture is engine-driven.** When `Session::round_trip` or the URC reader hits a recoverable error, timeout, or unknown line past `MAX_RESPONSE_BYTES`, it calls `sink.snapshot_on_error(...)` so the host can flush a buffered window. The buffered window lives in the in-flight slot. The engine never writes files itself — it does not depend on `std::fs`. Host implementation in `cellctl` decides whether to write a dump file. This layers naturally on top of PR #21's silent-failure cleanup (`af46273`) — the codebase is being scrubbed of silent failure modes; dump capture is the next layer.

**Dump wire format (recommendation):** line-oriented framing —

```
<unix_micros>\t<dir>\t<hex_payload>\n
```

where `<dir>` is `R` (modem→host) or `T` (host→modem). Self-contained, `grep`-able, `cut`-able with coreutils, hand-editable for redaction. Don't reach for `pcap-ng` until there's a need (Wireshark dissector, multi-stream multiplexing). Don't reach for protobuf until the format is proven.

A separate `[dev-dependencies]` section (or non-default `replay` feature) in `at-engine` carries the `ReplayTransport` decoder; the encoder is `core::fmt::Write` over the sink — no parser needed.

**Bundling vs. separate seams:** `DumpSink` is recommended as a standalone trait alongside `Telemetry` rather than bundled. Different lifetimes (`Telemetry` lives for the process; dump sinks are per-run / per-incident), different I/O profiles, and different volumes (metric-shaped vs. byte-shaped).

## Things explicitly out of scope

- **Do not move `src/platform`.** Different concern, different boundary, no win.
- **Do not move `src/observe` or `src/telemetry`.** They're cellctl-flavored.
- **Do not publish to crates.io.** Keep both as path dependencies in the workspace. Publishing locks API too early.
- **Do not change the `bin` / `testing` feature flag setup in `cellctl`.** That stays — only the new library crates avoid the dance.
- **Do not "modernize" the parser to use `nom` or similar while moving it.** The parser primitives are deliberate (small, no_std, alloc-light). Mechanical moves only.
- **No pcap-ng / Wireshark dissector for dumps.** Line-oriented hex format only until a second consumer needs structure.
- **No continuous always-on ring-buffer dump.** The "save on unexpected event" path keeps a small in-memory window; it does not require always-writing to disk.
- **No multi-modem multiplexed dumps in a single file.** One modem per file.
- **No cryptographic signing / tamper-evidence of dumps.** Out of scope unless dumps become evidence in customer support.

## Decision points to flag in the PR description

- Telemetry seam: trait vs fn-pointer callbacks. Recommend trait — better naming, easier to add methods (histogram, gauge) later.
- `DumpSink` as a standalone trait vs. bundled into `Telemetry`. Recommend standalone — different lifetimes, different I/O profiles, different volume.
- Dump format: line-oriented hex + tabs vs. pcap-ng vs. protobuf. Recommend line-oriented hex until a second consumer needs structure.
- URC dispatch: reader thread vs single-threaded poll loop. The codebase already uses a thread for the `QueueObserver` exporter (see `CLAUDE.md`), so a reader thread is consistent. Single-threaded would only make sense with async, which is a much bigger lift.
- Whether to also introduce an `embedded-io-async` feature in `at-engine`. Probably no — the synchronous `Transport` trait is fine for the platform target. Revisit only if a consumer needs async.

## Pointers to source-of-truth

- Repo root: `/var/home/pawel/repos/cellctl-internal/` (this checkout is `pr-21/`, a worktree).
- Project rules: `CLAUDE.md` at repo root. Read it first. The `Layout`, `Why no_std`, `Build/test split`, and `Worktree` notes are all relevant.
- Original chat where this plan was scoped: 2026-04-26 session reviewing PR #21. The plan supersedes the chat — if the chat and this file disagree, this file wins (and update it).
