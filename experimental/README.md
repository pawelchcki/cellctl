# `experimental/` — unfinished, no stability promise

Everything under this directory is **work in progress**. It is here because it
is useful enough to keep building and testing in CI, not because it is done.

If you are looking for the supported surface of `cellctl`, it is not in here.

## What "experimental" means for these crates

- **No API stability.** Types, function signatures, CLI flags, and JSON output
  shapes change without deprecation, without a migration note, and without a
  version bump. Do not build anything you care about on top of them.
- **Not enabled by default.** Nothing in a default `cargo build` pulls these
  in. The `cellctl operator` subcommand is gated behind the off-by-default
  `cli-operator` cargo feature, and running it prints an experimental warning
  to stderr.
- **Thin or absent test coverage in places.** Some paths are exercised only by
  hand against a live SIM, which means they are exercised rarely.
- **Nothing outside `experimental/` may depend on these crates** except through
  an off-by-default feature. The `cellctl` binary reaches
  `operator-subcommand` only via `cli-operator`, and injects its HTTP client at
  the `HttpFactory` seam so no experimental code imports `crate::telemetry`.

## The specific caveat for the operator crates

These talk to Polish carrier self-care APIs (Orange, Play24) that are
**reverse-engineered and undocumented**. There is no published contract, no
sandbox, and no one to file a bug with. Endpoints, cookie names, OAuth2 flows,
token lifetimes, and response shapes are all observed behaviour that the
carrier can change at any time — and has. A green test run means the fixtures
still parse, not that the live API still works.

Some flows additionally only work from a specific network position: Play24's
`sim_auto_login` mints cookies only for requests transiting Play's GGSN, so it
fails off-network by design.

Credentials handled here (offline tokens, session cookies, OAuth2 codes) are
long-lived carrier account credentials. They are redacted in `Debug` output,
but `status`/`login` deliberately print them to stdout when you ask for them.

## Contents

| crate | what it is |
| --- | --- |
| `operator-apis` | `no_std` + `alloc` protocol layer: URL forms, cookie/302 handling, response decode for Orange + Play24. |
| `operator-subcommand` | The `cellctl operator` subcommand (`status` / `login` / `bootstrap`), `no_std`, shipped inside the `cellctl` binary behind `cli-operator`. |
| `operator-cli` | Std-side `cellctl-operator` sidecar binary. Exists because the carrier endpoints only negotiate TLS 1.2 and the `no_std` stack (`reqwless` + `embedded-tls`) is TLS 1.3-only. |

## Graduating something out of here

Move it out when it has a stable API, real test coverage that does not depend
on a live SIM, and an owner. Until then it stays here, where the directory name
does the warning for us.
