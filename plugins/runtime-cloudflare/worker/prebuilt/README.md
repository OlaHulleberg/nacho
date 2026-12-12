# Cloudflare Worker release

Run `plugins/runtime-cloudflare/worker/prebuilt/build.sh /tmp/nacho-release` from
the repository root on Linux with Rust and the wasm32-unknown-unknown target,
Node 24.24.0, npm, Python 3.11+, gzip and Docker. Choose a new output directory.
The script installs worker-build 0.9.0 if necessary. It runs the locked npm
toolchain in a disposable directory with a clean home and no account credentials.

For a local check without Docker, run these commands from the Worker directory
with worker-build 0.9.0 installed.

```sh
worker-build --release
python3 -B prebuilt/package_worker.py --desktop-only /tmp/nacho-desktop
python3 -B prebuilt/test_prebuilt.py /tmp/nacho-desktop
```

## Lease smoke test

The isolate smoke test uses Miniflare and the packaged Worker. A test-only
module controls the clock, recreates the pool owner on its existing storage
and delivers duplicate alarms. Local fixtures handle all outbound requests.
Two streaming turns share one VM. Both clients disconnect, one turn is
cancelled and the other runs for 12 simulated minutes. The test checks for
one initial grant, 12 renewals and one stop after 60 seconds of idle time.
A separate workspace command checks short grants, operation expiry, a new
holder arriving during grace and a late completion from the old holder.

The pool owns shared ACP leases and maintenance timers. Each session owns
its workspace leases. The Worker requests 300 seconds per grant and renews
after 60 seconds or half the observed remaining window, whichever comes
first. A request with no timeout has a one-hour lease deadline. Bounded
requests get 30 seconds of margin, up to the same cap. If a request loses
its response, its holder expires at the deadline. A failed idle stop leaves
the VM to archive at the provider deadline.

## Release contract

The existing `manifest.json` and loose modules remain available for older
desktops. The new `cf-build-output.json` records the Worker API, tool versions,
archive names, per-file SHA-256 digests and the container image identity.

| Variant | R2 | Sandbox image |
| --- | --- | --- |
| isolate | No | None |
| r2 | nacho-storage | None |
| container | nacho-storage | cf-sandbox-image.tar.gz |

Verify `SHA256SUMS.sigstore.json` against `SHA256SUMS` and the expected repository,
release workflow and source revision before trusting the checksums. Verify the
index and selected assets, extract one archive into an empty directory and
check its exact file list and digests against the index. Each archive contains
the complete `.cloudflare/output/v1/` tree, including the hidden directory.

The [cf project commands](https://developers.cloudflare.com/cf/projects/)
accept this tree with `cf deploy --prebuilt --dry-run`. Use the pinned CLI from
the index. For the container variant, first load the verified image with
`docker image load -i cf-sandbox-image.tar.gz` and check the local tag and
image ID against the index. The Dockerfile build leaves only a local image
reference in Build Output. Keep the existing scheduling policy until the
application is migrated separately.

The CLI represents the v1 and v2 SQLite migrations as Durable Object exports.
The verifier checks both the original migration history and its resulting
classes. Miniflare exercises authentication, health and session events on the
extracted desktop variants with an ephemeral local token. Before switching
deployment paths, upgrade two disposable accounts using the same verified
assets and check session events, bindings, storage and existing secrets.

## Desktop deployment

Install cf 1.1.0 and a GitHub CLI version that supports
`gh attestation verify --bundle --source-ref`. The desktop plugin looks in
`~/.bun/bin`, `~/.local/bin`, `~/.volta/bin`, Homebrew and system bin directories.
It accepts checksums attested by the release workflow on the main branch of
OlaHulleberg/nacho, including when using a mirror via `NACHO_CF_WORKER_BUNDLE_URL`.

Use the default cf profile for browser sign-in or set `CLOUDFLARE_API_TOKEN`
in the host environment for headless use. If several accounts are accessible,
set `CLOUDFLARE_ACCOUNT_ID`. Older installations without a saved account ID
also need this variable for their first update. Nacho checks the legacy account
label against the CLI identity and saves the selected ID after deployment.

Desktop setup selects the R2 variant when the CLI can list buckets and the
isolate variant otherwise. Updates reuse the saved variant. Only initial
setup supplies the generated Worker secret. CI deploys the container variant
and restores the matching image before deployment.

Run `cargo test --locked -p nacho-host-local --test cloudflare_deploy_e2e`
from the repository root on Unix with Bash, Python 3, OpenSSL and the
wasm32-wasip2 target installed. The test uses isolated homes, local signed
fixtures and executable CLI harnesses for both native and Wasmtime deployments.

## Release negotiation

The release workflow embeds its run number, source SHA and release tag in
the Worker. Both desktop variants must report the same identity through
authenticated health checks before packaging. The signed checksums cover
the resulting index, including the supported API range and SQLite schema.
Local builds without workflow metadata use sequence zero for smoke tests
and cannot be installed from a release feed.

Desktop checks health at native startup, on refresh and before a turn if
the last observation is over five minutes old. Compatible Workers can run
without CLI access. **Check for updates** verifies the index before showing
a candidate. An API-only legacy Worker can move to an identified release
without an API bump. Automatic installation is reserved for an older,
incompatible API. All installs recheck the live identity and require a
matching health response before marking the target verified.

In desktop storage, `runtime_cf` keeps `deployment:<account>` for the last
attempt and `rejected:<account>` for a stale or incompatible candidate.
The per-account and source SHA log records the claim and outcome. Only
the first claimant runs deploy. A later matching probe can confirm an
uncertain outcome. Rollback records identify the previous healthy build
and its manifest digest when known. They never trigger a downgrade.
