# Cloud account and profile sync

Call `service.runtime.cloudflare` with JSON. The direct methods below return JSON values. They also work as `ui_action` action IDs with the same input under `payload`. Use that route for interactive login and provisioning so the host applies its long-running UI timeout. Read the result under `data` and check the outer `ok` and `message`.

| Method | Input | Result |
| --- | --- | --- |
| `discover_account` | `{}` | Interactive CLI sign-in if needed, then account status. Pass `{"switch_account":true}` to request a new login before enrollment. |
| `check_account` | `{}` | Same status without a login prompt |
| `deploy_new_account` | `{"account_id":"…","device_name":"Desktop"}` | Deployment, enrollment and initial sync |
| `enroll_existing_account` | `{"account_id":"…","device_name":"Laptop"}` | Device enrollment and initial sync |
| `sync_now` | `{}` | `{ok, hydrated, last_pull_rev, pushed, summary}` |
| `list_devices` | `{}` | `{current_device_id, devices}` |
| `revoke_device` | `{"device_id":"dev_…"}` | `{ok}` |
| `search_threads` | `{"q":"…"}` | `{items}` |
| `set_worker_secret` | `{"name":"BOAT_API_KEY","value":"…"}` | `{ok}` after a CLI secret update via stdin |

## Desktop Devices

Each device has `device_id`, `name`, `hydrated`, `created_at_ms`, `last_seen_ms`, nullable `revoked_at_ms`, and `current`. Pass the returned `current_device_id` alongside `device_id` to guard revocation against an account switch. Listing and revocation require device authentication, not CLI or storage permissions.

The `device_pairing` capability on the onboarding entry enables **Show QR code**. This is a local desktop `ui_action` only, not a direct service method. The in-process host must use `application/vnd.nacho.local-ui+json`, desktop client context, and payload `{"current_device_id":"dev_…"}` from the list. Generic HTTP, plugin callers and older hosts cannot issue a code.

With `pairing_challenge_v1`, the desktop sends only a challenge ID and nonce hash to `POST /sync/enroll/challenge`. The Worker verifies the active device, assigns a five-minute expiry and stores the proof in R2. On older Workers (or HTTP 404), the desktop verifies CLI ownership, deployed bindings, authenticated health and device status before uploading the proof via the CLI. Pairing requires `account_sync_v1` and `NACHO_STORAGE` backed by `nacho-storage`; it never falls back to bootstrap. Treat `data.ephemeral_image` (`mime_type`, `data_base64`, `expires_at_ms` in Unix milliseconds) as a one-use credential. Display it privately in memory; never log, cache, sync, or persist it. Discard it on dismissal, expiry, or account change. Dismissing an unused code does not revoke it.

## Onboarding

1. Inspect `status`. Both `NewAccount` and `ExistingAccount` include `account`, `account_id`, `worker_name` and `worker_url`. The URL is empty before the first deployment. Existing accounts add `worker_api`, `has_account_sync`, `needs_upgrade` and `summary`. The summary can be null before enrollment. For `Error`, show `message` and inspect `kind` and `no_changes_made`. Never infer absence from an error.
2. Pass the discovered account ID back to pin the CLI operation. It is optional, as is the device name, which defaults to Desktop.
3. The connection result contains `ok`, `account`, `account_id`, `worker_url`, `deployment_id`, `device_id`, `summary` and `sync`. The summary includes `thread_count`, `boat_ready` and `signed_in_harnesses`. The plugin stores the device ID and its bearer token locally. Use `sync_now` to retry a failed hydrate or request a fresh incremental sync.

## Compatibility and storage

The desktop requires Worker API 6 or later. A saved configuration without a device ID and an `ndev_` token keeps its account ID and Worker URL. Select **Reconnect & enroll** to enroll the device and start profile sync.

Discovery checks that `NACHO_SESSION` binds to `NachoSessionDo`. The plugin reads the workers.dev URL from `cf workers get`. If bindings are missing, it uses `cf workers deployments list` and `cf workers versions get` to check the version serving traffic, not the most recent upload. Discovery stops if traffic is split or the URL or bindings cannot be verified.

Before enrollment, discovery sends an empty JSON object to `POST /sync/enroll` and requires HTTP 400 with `invalid_request`. Enrollment uses an R2 challenge or, for deployments without R2, a one-time `NACHO_BOOTSTRAP_TOKEN`. The desktop verifies `/health` with the issued device token before saving the connection.

Account sync stores plaintext JSON, including portable provider and GitHub credentials. The combined portable keys and values must stay below 50,000 bytes. Plugin reconciliation uses the local signed repository installer. Unavailable installs remain pending until a later pull. Worker secrets, device tokens, WASM binaries, local checkout paths, and transient navigation state stay outside the profile.

Workspace records sync repository URLs, not local checkout paths. A GitHub repository can start a cloud thread without a local folder. The runtime publishes the repository and branch before dispatching the turn. If publication fails or the workspace has no supported remote, the turn stops rather than opening an empty sandbox. Local folder uploads remain best effort.
