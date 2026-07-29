# Publishing public crates

The workspace publishes three independent reusable crates. Product binaries,
hardware adapters, test infrastructure, SMS orchestration, and experiments
remain private.

## Public packages

| Release order | Path | crates.io package | Rust library |
| ---: | --- | --- | --- |
| 1 | `ubus/` | `cellctl-ubus` | `ubus` |
| 2 | `at-codec/` | `cellctl-at-codec` | `at_codec` |
| 3 | `at-engine/` | `cellctl-at-engine` | `at_engine` |

Package names carry the project prefix while library targets keep their short
import names. `cellctl-at-engine` depends on `cellctl-at-codec` with both a
crates.io version and a local path, so workspace builds use local sources and
the packaged crate resolves its dependency from crates.io.

The crates have independent versions. They do not share a version group.

## Private packages

Every other workspace member has `publish = false`, including:

- the workspace root (`cellctl`);
- `sms/`;
- `ubus/broker/`, `ubus/testkit/`, and `ubus/libubox-sys/`;
- `nolibc-rt/` and `mediatek/`; and
- all packages under `experimental/`.

Do not add another package to the public set by removing `publish = false`
alone. Publication also requires an explicit `release-plz.toml` package entry
and a separate API and package-content review.

## Automated releases after 0.1.0

[`release-plz.toml`](../release-plz.toml) disables release management
workspace-wide and opts in only the three public packages. It also sets
`release_always = false`, so `release-plz release` publishes only a commit
created by merging a `release-plz-*` release PR.

On each push to `main`, [the release workflow](../.github/workflows/release-plz.yml)
creates or updates the release PR. A separate release job runs only when the
push is associated with a merged `release-plz-*` PR, or when manually retried
from `main`. The release job:

- uses the `crates-io` GitHub environment;
- requires `contents: write`, `pull-requests: read`, and `id-token: write`;
- relies on release-plz to exchange the GitHub OIDC identity for a short-lived
  crates.io token; and
- creates the per-package Git tag and GitHub release.

Workspace defaults produce tags such as
`cellctl-at-codec-v0.1.1`. The workflow must never contain
`CARGO_REGISTRY_TOKEN` or `rust-lang/crates-io-auth-action`.

Repository administration must retain these controls:

1. GitHub Actions may create and approve pull requests, while the repository
   default workflow token permission remains read-only and each job declares
   its own permissions.
2. The `crates-io` environment permits deployments only from `main`.
3. `pawelchcki` is a required reviewer for the environment.
4. “Prevent self-review” remains disabled so the sole maintainer can approve a
   release initiated by their own merge.
5. Administrator bypass remains disabled, so the approval cannot be skipped.
6. No crates.io token is stored as a repository or environment secret.

After all initial releases exist, configure one crates.io trusted publisher
for each package with these exact values:

| Field | Value |
| --- | --- |
| GitHub owner | `pawelchcki` |
| Repository | `cellctl` |
| Workflow | `release-plz.yml` |
| Environment | `crates-io` |

Then enable trusted-publishing-only mode for each crate.

## Initial 0.1.0 bootstrap

crates.io cannot create a new crate through trusted publishing. The three
initial versions therefore require a temporary local token:

1. Merge the package and automation changes to a clean public `main` commit.
2. Create a dedicated crates.io token with only `publish-new` and
   `publish-update`. Keep it local; never add it to GitHub.
3. Reconfirm that all three names are unclaimed.
4. Inspect each package archive:

   ```sh
   cargo package -p cellctl-ubus --list
   cargo package -p cellctl-at-codec --list
   cargo package -p cellctl-at-engine --list
   ```

5. Run all package checks and publish `cellctl-ubus`:

   ```sh
   cargo publish -p cellctl-ubus --dry-run
   cargo publish -p cellctl-ubus
   ```

6. Dry-run and publish `cellctl-at-codec`, then wait until version `0.1.0` is
   visible in the crates.io index:

   ```sh
   cargo publish -p cellctl-at-codec --dry-run
   cargo publish -p cellctl-at-codec
   cargo search cellctl-at-codec --limit 1
   ```

7. Only after the codec is indexed, dry-run and publish the engine. Its
   packaged dependency must resolve from crates.io:

   ```sh
   cargo publish -p cellctl-at-engine --dry-run
   cargo publish -p cellctl-at-engine
   ```

8. Create `cellctl-ubus-v0.1.0`, `cellctl-at-codec-v0.1.0`, and
   `cellctl-at-engine-v0.1.0` GitHub releases at the exact published commit.
9. Configure the three trusted publishers, enable trusted-only mode, and
   revoke the bootstrap token.

Published crate versions are permanent. Do not upload a crate until its
archive, dry-run, and independently extracted build have succeeded.

## Release checks

Before every release:

1. Run `cargo fmt --all -- --check`.
2. Run Clippy with warnings denied and all tests for the three public crates.
3. Confirm Cargo metadata reports exactly three publishable packages and the
   library target names remain `ubus`, `at_codec`, and `at_engine`.
4. Inspect every `cargo package --list` result for internal fixtures,
   credentials, generated artifacts, and missing README or changelog files.
5. Verify each extracted `.crate` builds independently.
6. Validate the workflow syntax and review action pins and job permissions.

No minimum supported Rust version is claimed for the initial release.
`rust-version` remains unset until a stable-toolchain compatibility matrix is
established.

See the [Cargo publishing reference](https://doc.rust-lang.org/cargo/reference/publishing.html)
and [release-plz trusted-publishing quickstart](https://release-plz.dev/docs/github/quickstart)
for upstream behavior.
