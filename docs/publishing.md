# Publishing public Cellctl crates

This repository publishes two independent reusable crates. Product binaries,
hardware adapters, SMS orchestration, runtime support, and experiments remain
private.

The OpenWrt ubus library is now the independent
[`ubus-zero`](https://github.com/pawelchcki/ubus-zero) project and has its own
release lifecycle.

## Public packages

| Release order | Path | crates.io package | Rust library |
| ---: | --- | --- | --- |
| 1 | `at-codec/` | `cellctl-at-codec` | `at_codec` |
| 2 | `at-engine/` | `cellctl-at-engine` | `at_engine` |

Package names carry the project prefix while library targets keep their short
import names. `cellctl-at-engine` depends on `cellctl-at-codec` with both a
crates.io version and a local path, so workspace builds use local sources and
the packaged crate resolves its dependency from crates.io.

The crates have independent versions.

## Private packages

Every other workspace member has `publish = false`, including:

- the workspace root (`cellctl`);
- `sms/`;
- `nolibc-rt/` and `mediatek/`; and
- all packages under `experimental/`.

Do not add another package to the public set by removing `publish = false`
alone. Publication also requires an explicit `release-plz.toml` package entry
and a separate API and package-content review.

## Automated releases after 0.1.0

[`release-plz.toml`](../release-plz.toml) disables release management
workspace-wide and opts in only the two public packages. It also sets
`release_always = false`, so `release-plz release` publishes only a commit
created by merging a `release-plz-*` release PR.

On each push to `main`, [the release workflow](../.github/workflows/release-plz.yml)
creates or updates the release PR. Publishing runs only when that PR is merged,
or when a protected retry is manually dispatched from `main`. The release job:

- uses the reviewer-protected `crates-io` GitHub environment;
- has `contents: write`, `pull-requests: read`, and `id-token: write`;
- relies on release-plz to exchange the GitHub OIDC identity for a short-lived
  crates.io token; and
- creates per-package Git tags and GitHub releases.

Workspace defaults produce tags such as `cellctl-at-codec-v0.1.1`. The workflow
must never contain `CARGO_REGISTRY_TOKEN` or
`rust-lang/crates-io-auth-action`.

Repository administration must retain these controls:

1. GitHub Actions may create pull requests, while the default workflow token
   permission remains read-only and each job declares its own permissions.
2. The `crates-io` environment permits deployments only from `main`.
3. `pawelchcki` is a required reviewer.
4. “Prevent self-review” remains disabled so the sole maintainer can approve.
5. Administrator bypass remains disabled.
6. No crates.io token is stored as a repository or environment secret.

After bootstrap, configure one trusted publisher for each package:

| Field | Value |
| --- | --- |
| GitHub owner | `pawelchcki` |
| Repository | `cellctl` |
| Workflow | `release-plz.yml` |
| Environment | `crates-io` |

Then enable trusted-publishing-only mode for both crates.

## Initial 0.1.0 bootstrap

crates.io trusted publishing cannot create a brand-new package. The first
versions require one temporary local token:

1. Merge the validated automation changes to a clean public `main` commit.
2. Create a dedicated crates.io token with only new/update publish capability.
   Keep it local and never add it to GitHub.
3. Reconfirm that both names are unclaimed.
4. Inspect and dry-run the codec:

   ```sh
   cargo package -p cellctl-at-codec --list
   cargo publish -p cellctl-at-codec --dry-run
   cargo publish -p cellctl-at-codec
   ```

5. Wait until `cellctl-at-codec` `0.1.0` is visible in the registry index.
6. Inspect, dry-run, and publish the engine; its packaged codec dependency must
   resolve from crates.io:

   ```sh
   cargo package -p cellctl-at-engine --list
   cargo publish -p cellctl-at-engine --dry-run
   cargo publish -p cellctl-at-engine
   ```

7. Create matching `cellctl-at-codec-v0.1.0` and
   `cellctl-at-engine-v0.1.0` GitHub releases at the exact published commit.
8. Configure both trusted publishers, enable trusted-only mode, and revoke the
   bootstrap token.

Published versions are permanent. Do not upload until archive inspection,
independent extraction, and dry-run checks are all green.

## Release checks

Before every release:

1. Run formatting, Clippy with warnings denied, and tests.
2. Confirm Cargo metadata reports exactly two publishable packages and library
   target names `at_codec` and `at_engine`.
3. Inspect both `cargo package --list` results for fixtures, credentials,
   generated artifacts, and missing README/changelog files.
4. Verify each extracted `.crate` builds independently.
5. Validate workflow syntax, action pins, and job permissions.

No minimum supported Rust version is claimed for the initial release;
`rust-version` remains unset until a stable compatibility matrix exists.

See the [Cargo publishing reference](https://doc.rust-lang.org/cargo/reference/publishing.html)
and [release-plz trusted-publishing guide](https://release-plz.dev/docs/github/quickstart).
