# Cloudflare Worker release

Run `plugins/runtime-cloudflare/worker/prebuilt/build.sh /tmp/nacho-release` from
the repository root on Linux with Rust and the wasm32-unknown-unknown target,
Node 26.15.1, npm, Python 3.11+, gzip and Docker. Choose a new output directory.
The script installs worker-build 0.9.0 if necessary. It runs the locked npm
toolchain in a disposable directory with a clean home and no account credentials.

For a local check without Docker, run these commands from the Worker directory
with worker-build 0.9.0 installed.

```sh
worker-build --release
python3 -B prebuilt/package_worker.py --desktop-only /tmp/nacho-desktop
python3 -B prebuilt/test_prebuilt.py /tmp/nacho-desktop
```

## JavaScript isolate

Building the wasm32 Worker also needs Node and npm. The build script installs
the locked `js-vm/` dependencies with lifecycle scripts disabled in Cargo's
output directory. It embeds the bundled entrypoint (including CodeMode's
`runtime.js`) and QuickJS-NG Wasm. Native tests do not need npm.

Both CodeMode and direct isolate JS/TS use `LOADER.get` with an ID derived
from the compatibility date and these two static modules. Code, input, and
tool access are per-call RPC arguments, never loader configuration. Each call
instantiates a fresh VM with a 64 MiB heap and 512 KiB stack limit. Only
CodeMode receives a tool callback; the worker has no outbound network.
The entrypoint CPU cap backs up the VM interrupt because production Workers
clocks only advance after I/O. The separate shell isolate retains its network policy.

The desktop-only release check above runs `js_vm.mjs` in Miniflare. It
records loader IDs across 100 distinct CodeMode programs and direct execution,
reports module size and first-request time, and exercises RPC, approval,
resource limits, and recovery. Local timings are not deployed startup metrics.

## Account sync

API 6 advertises `account_sync_v1` at `GET /health`.
Send `Authorization: Bearer <device_token>` on every request except enrollment.
The `account-v1` object stores plaintext
configuration and thread metadata. Send only portable settings. Keep credentials
out of config and model data.

### Enrollment

`POST /sync/enroll` accepts exactly one of these JSON objects (8 KiB maximum).
Replace the example values with fresh proof material. Device names are trimmed
and must contain 1 to 128 UTF-8 bytes.

```json
{"device_name":"Laptop","challenge_id":"aBcDef1234567890","nonce":"random nonce"}
{"device_name":"Laptop","bootstrap_token":"one-time secret"}
```

For R2, put `{"nonce_sha256":"<lowercase SHA-256 hex>","expires_at_ms":1800000000000}`
at `nacho/enroll/{challenge_id}` in the private `NACHO_STORAGE` bucket.
Use a random ID matching `[A-Za-z0-9_-]{16,128}`. The Worker deletes the object
before checking the proof. Without R2, a configured `NACHO_BOOTSTRAP_TOKEN`
can enroll one device. Set a fresh token for each additional device.

The HTTP 200 response has this shape. Save the token at enrollment. The device list
omits it. The summary counts non-deleted threads, reports Boat provider readiness,
and lists signed-in harness IDs. If the pool is unavailable the last two fields
default to `false` and `[]`.

```json
{
  "device_id": "dev_0123456789abcdef",
  "device_token": "ndev_<64 lowercase hex digits>",
  "rev": 2,
  "summary": {"thread_count":1,"boat_ready":false,"signed_in_harnesses":[]}
}
```

### Pull and push

Call `GET /sync/changes?after_rev=0` to hydrate a new device before pushing.
A push before hydration returns HTTP 409 with `{"error":"hydrate_required"}`.
Each subsequent pull takes the last successfully applied **pull** revision.
Enrollment and push revisions can include changes the device has yet to read.
The config and thread arrays include tombstones and contain rows with `rev > after_rev` in
ascending revision order. Omitting `after_rev` requests full hydration.
Only full hydration includes `summary`. Every pull includes the complete
`active_sessions` list, even if no rows changed.

```json
{
  "rev": 2,
  "active_sessions": [],
  "config_items": [{
    "collection": "projects", "item_key": "app", "value_json": "{\"name\":\"App\"}",
    "updated_at_ms": 1700000000000, "updated_by": "dev_0123456789abcdef", "rev": 1
  }],
  "threads": [{
    "session_id": "thread_123", "title": "App", "title_source": "manual",
    "kind": "thread", "parent_session_id": null, "forked_from_seq": null,
    "runtime_id": "cloudflare", "project_id": "app", "model_json": null,
    "last_seq": 3, "archived": false, "deleted": false,
    "created_at_ms": 1700000000000, "updated_at_ms": 1700000000001, "rev": 2
  }],
  "summary": {"thread_count":1,"boat_ready":false,"signed_in_harnesses":[]}
}
```

`POST /sync/push` accepts `{"config_items":[],"threads":[]}`. Use the same row
shapes as the pull response. Omit server-assigned `rev` and `updated_by`.
The author is the device ID. Either array can be omitted.
The request limit is 1 MiB and 256 rows total. The HTTP 200 response contains
counts, for example `{"rev":2,"applied_config":1,"applied_threads":1}`.

- Supply `value_json` as a JSON-encoded string or explicit JSON null to delete.
  The string `"null"` stores a live JSON null value. `model_json` is also
  a JSON-encoded string or null. Each string can contain up to 65,536 bytes.
- Use nonempty keys and IDs up to 512 bytes. Titles can contain up to 4,096
  bytes. Numbers are integers from 0 through 9007199254740991. Timestamps
  use Unix milliseconds.
- The optional fields `parent_session_id`, `project_id`, `model_json` and
  `forked_from_seq` default to null. The first three accept strings and
  the last accepts an integer. `archived` and `deleted` default to false.
  `kind` accepts `thread` (default), `fork` or `subagent`.
- Newer timestamps win, with ties going to the incoming row. Higher title
  priority wins across timestamps, in descending order `manual`, `auto`,
  `seed`. The largest `last_seq` survives. Set `deleted` to true to
  remove a thread from search.

### Watching an account

When health advertises `account_watch_v1`, upgrade `GET /sync/watch?after_rev=N`
to a WebSocket with a device bearer token.
The first frame is `{"type":"hello","rev":2,"active_sessions":[]}`. Compare
the current revision with the last applied pull revision, including on reconnect.
Pull changes when the revision advances. A `changed` frame carries the new
`rev`. Session updates also include `session_id` and a nullable `running` flag.
A push skips sockets belonging to the sender. Send text `ping` for a `pong`
response. Revoking the device closes its sockets with code 4001 and reason
`device_revoked`. A session expires after 90 seconds without a heartbeat.

### Devices and search

| Request | JSON body | HTTP 200 JSON response |
| --- | --- | --- |
| `GET /sync/devices` | None | `{"devices":[{"device_id":"dev_0123456789abcdef","name":"Laptop","hydrated":true,"created_at_ms":1700000000000,"last_seen_ms":1700000000100,"revoked_at_ms":null,"current":true}]}` |
| `POST /sync/devices/revoke` | `{"device_id":"dev_0123456789abcdef"}` | `{"ok":true}` |
| `GET /sync/search?q=app` | None | `{"items":[{"session_id":"thread_123","title":"App","snippet":"App","updated_at_ms":1700000000001,"archived":false,"project_id":"app"}]}` |

Revoked devices remain listed with a numeric
`revoked_at_ms`. The account object
checks revocation on every sync request. Revocation clears the handling
isolate's cache immediately. Other isolates can cache successful verification
for up to 15 seconds for other routes. Search returns up to 50 ranked
non-deleted results, including archived threads. The project ID can be null.

## Pool revisions

Authenticated `GET /health` includes `pool_revisions_v1` in `capabilities`.
Check the latest observation for the selected deployment. Older Workers
omit the capability. Schema 1 and the existing `sandbox-pool` and
`ui` objects stay in place. Their status and service RPCs remain available,
while turn and workspace routes require an ordinary session ID.

- `GET /pool/projection` returns the policy and revision, enabled sandbox,
  ACP host and harness IDs, effective provider budgets, usage and eligibility,
  and the stored VM ID and observation timestamps. It uses the same period
  as the registry list. Supply `?now_ms=<unix milliseconds>` to inspect the
  month used by timestamped executions. Reading the binding makes no VM call.
- `POST /pool/apply` accepts a JSON object such as
  `{"expected_revision":0,"patch":{"strategy":"round_robin"},"operation_id":"edit-1"}`.
  A patch can also set `pinned_provider_id` (null clears), `budgets` (replace
  each named provider policy or reset it with null), `active_host_id`,
  `idle_timeout_secs`, `disabled_hosts` and `disabled_harnesses`. A stale edit
  returns HTTP 409 with the current `revision`. Read again and submit a
  resolved edit with a fresh ID.
- `POST /pool/record_usage` accepts a sandbox usage request plus
  `operation_id`. The existing pool `service.sandboxes/record_usage` RPC
  uses the same ledger when an ID is present. Untagged calls retain legacy
  behavior. Usage leaves the policy revision unchanged.

Use one unique ID per operation across the deployment. Retry an uncertain
result with the same request and ID. SQLite saves the receipt with the
change and returns the original result on replay. Reusing the ID with
different inputs returns HTTP 409. On Workers with `pool_revisions_v1`, the
desktop skips the old pool and session imports, exports and VM state merges.
The Worker rejects direct writes to those settings through session RPCs.

## Workspace revisions

Deploy the Worker before using the new desktop uploader. A Worker without
the manifest endpoint cannot acknowledge a revision, so a project-backed
turn stops before dispatch.

All three routes are relative to `/sessions/{id}/`.

- `GET workspace/manifest` returns the committed receipt and any pending
  upload. Pending entries are reusable only for the same revision and
  matching file size and SHA-256.
- `POST workspace/batch` stages UTF-8 files outside the live VFS. Its
  response names the revision and each staged file's size and SHA-256.
- `POST workspace/commit` checks the parent revision, deletion set,
  hydration data, file contents and concurrent VFS edits. One SQLite
  transaction publishes the changes and receipt. If the response is lost,
  the next turn reads the committed receipt before uploading.

A desktop pull checks all incoming paths against the receipt and any Boat
baseline digests. On conflict, save both versions and reconcile the files
before retrying. A sleeping VM must resume through workspace execution
before its changes can be read. Reading status never wakes it.

Boat uses Python 3.8+ and Git on the VM. A sibling file outside the checkout
holds the baseline, including the original text needed for unified diffs.
Do not remove it while the workspace is in use. A legacy VM can reconstruct
its baseline on execution when its original input hashes still match.
Changed binary files and symbolic links require separate collection. The
collector reports an error and leaves them in place. Generated directories
(`target`, `node_modules`, `dist` and `build`) and Git internals are excluded.

## Shared ACP host

Configure `BOAT_API_KEY` once as a Worker secret for a new deployment using
Boat. A migrated pool can keep its existing deployment binding. Sessions
discard legacy copies of ACP connection settings at boot and keep their
external session IDs. The desktop never seeds the Worker from a local key.
A desktop that previously shared an ACP VM with this deployment uses a
separate VM identity when switched back to local mode.

Authenticated `POST /pool/manage` routes ACP settings, sign-in, CLI updates
and model discovery to the named `sandbox-pool` object. For example,
`{"service":"service.acp_remote","method":"check_health","input":null}`
returns the host status without a private endpoint. Policy edits also
require `expected_revision` and `operation_id`. An unreachable pool returns
an error and leaves local VMs untouched.

Only the pool mounts the Boat ACP host. After turn admission the session
requests an internal grant for its harness and streams directly to the
proxy. The grant has a 30-second admission window. The alarm-backed VM
lease lives until the turn finishes or its operation deadline expires.
Neither the endpoint grant nor the lease RPC is a public Worker route.

The isolate smoke test seeds old SQLite rows, counts kernel mounts under
concurrent first requests, races two clients, compares projections to
legacy reads and retries edits and usage after restarting the pool.
The ownership test races Settings and two sessions on a sleeping host,
checks for one wake and repair, inspects session SQLite writes and verifies
that an expired grant releases its lease without contacting the proxy.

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

`cf-build-output.json` records the Worker API, tool versions,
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
accept this tree with `cf deploy --prebuilt --dry-run`. The release build pins
its CLI for reproducibility; desktop installs need not match that exact version.
For the container variant, first load the verified image with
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

Install a stable cf 1.x release (1.2.0 or later) and a GitHub CLI version that supports
`gh attestation verify --bundle --source-ref`. The desktop plugin looks in
`~/.bun/bin`, `~/.local/bin`, `~/.volta/bin`, Homebrew and system bin directories.
It accepts checksums attested by the release workflow on the main branch of
OlaHulleberg/nacho, including when using a mirror via `NACHO_CF_WORKER_BUNDLE_URL`.

Use the default cf profile for browser sign-in or set `CLOUDFLARE_API_TOKEN`
in the host environment for headless use. If several accounts are accessible,
set `CLOUDFLARE_ACCOUNT_ID`.

Desktop setup selects the R2 variant when the CLI can list buckets and the
isolate variant otherwise. Updates reuse the saved variant. Enrollment uses an R2
challenge or a one-time bootstrap token. CI deploys the container variant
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

Desktop verifies health after device enrollment and on refresh. Compatible
Workers can run without CLI access. **Check for updates** verifies the index
before showing a candidate. Installs require a matching authenticated health
response before marking the target verified.

In desktop storage, `runtime_cf` keeps `deployment:<account>` for the last
attempt and `rejected:<account>` for a stale or incompatible candidate.
The per-account and source SHA log records the claim and outcome. Only
the first claimant runs deploy. A later matching probe can confirm an
uncertain outcome. Rollback records identify the previous healthy build
and its manifest digest when known. They never trigger a downgrade.

## Remote session replay

When health advertises `turn_watch_v1`, attach with authenticated
`GET /sessions/{root}/turn/stream`. An idle session sends one SSE `idle`
frame and closes. An active session starts with a `snapshot` containing
the root log position `seq`, current `status`, and two maps keyed by session ID.
`drafts` holds text and `exec_drafts` holds objects with `text` and `backend`.
Live frames follow in order until `done` or `error`. The Worker sends a
keepalive comment after 15 seconds of silence. If a subscriber falls behind
and its 256-frame queue fills, reconnect and reconcile with the event log.
A concurrent turn or resume POST returns HTTP 409 with `{"error":"turn_busy"}`.

The stream carries typed status and sequenced session events. Each event
belongs to the root session or one of its subagents. Read the next page
from `GET /sessions/{root}/events?after_seq={cursor}&limit=256`. Add
`&child={id}` for a subagent in the same Durable Object. The root page
lists child session metadata for reconnects. The desktop advances each
cursor in the same SQLite transaction as its transcript or usage record.

To test a dropped event, duplicates, a child stream, a local-only entry
and a desktop restart, run the following from the Worker directory after
the desktop-only packaging commands above. This uses local Miniflare,
an isolated SQLite database and the native host integration test.

```sh
npm ci --prefix prebuilt --ignore-scripts --no-audit --no-fund
fixture=$(mktemp -d)
tar -xzf /tmp/nacho-desktop/cf-build-output-isolate.tar.gz -C "$fixture"
node prebuilt/sequence.mjs "$fixture"
```
