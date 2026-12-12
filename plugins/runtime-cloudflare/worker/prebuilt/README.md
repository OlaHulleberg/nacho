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
