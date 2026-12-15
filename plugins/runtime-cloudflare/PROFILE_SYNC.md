# Cloud account and profile sync

Call `service.runtime.cloudflare` with JSON. The direct methods below return JSON values. They also work as `ui_action` action IDs with the same input under `payload`. Use that route for interactive login and provisioning so the host applies its long-running UI timeout. Read the result under `data` and check the outer `ok` and `message`.

| Method | Input | Result |
| --- | --- | --- |
| `discover_account` | `{}` | Interactive CLI sign-in if needed, then account status. Pass `{"switch_account":true}` to request a new login before enrollment. |
| `check_account` | `{}` | Same status without a login prompt |
| `deploy_new_account` | `{"account_id":"…","device_name":"Desktop"}` | Deployment, enrollment and initial sync |
| `enroll_existing_account` | `{"account_id":"…","device_name":"Laptop"}` | Device enrollment and initial sync |
| `enroll_existing_account` | `{"worker_url":"https://…","deployment_id":"…","pair_code":"ABCD-2345","device_name":"Laptop"}` | Pair without a CLI |
| `sync_now` | `{}` | `{ok, hydrated, last_pull_rev, pushed, summary}` |
| `create_pair_code` | `{}` | `{pair_code, expires_at_ms, worker_url, deployment_id}` |
| `list_devices` | `{}` | `{devices}` |
| `revoke_device` | `{"device_id":"dev_…"}` | `{ok}` |
| `search_threads` | `{"q":"…"}` | `{items}` |
| `set_worker_secret` | `{"name":"BOAT_API_KEY","value":"…"}` | `{ok}` after a CLI secret update via stdin |

## Onboarding

1. Inspect `status`. Both `NewAccount` and `ExistingAccount` include `account`, `account_id`, `worker_name` and `worker_url`. The URL is empty before the first deployment. Existing accounts add `worker_api`, `has_account_sync`, `needs_upgrade` and `summary`. The summary can be null before enrollment. For `Error`, show `message` and inspect `kind` and `no_changes_made`. Never infer absence from an error.
2. Pass the discovered account ID back to pin the CLI operation. It is optional, as is the device name, which defaults to Desktop. For pairing, carry the URL and deployment ID from the device that created the code. Without a deployment ID or account ID, pairing assigns a persistent local ID derived from the issued device ID.
3. The connection result contains `ok`, `account`, `account_id`, `worker_url`, `deployment_id`, `device_id`, `summary` and `sync`. The summary includes `thread_count`, `boat_ready` and `signed_in_harnesses`. The plugin stores the device ID and its bearer token locally. Use `sync_now` to retry a failed hydrate or request a fresh incremental sync.

## Compatibility and storage

The desktop requires Worker API 6 or later. A saved configuration without a device ID and an `ndev_` token keeps its account ID and Worker URL. Select **Reconnect & enroll** to enroll the device and start profile sync.

Discovery checks that `NACHO_SESSION` binds to `NachoSessionDo`. If the CLI omits the URL or bindings, the plugin uses the pinned cf 1.1.0 API client to read the account subdomain and Worker settings. Check the bundled module path and exports in `src/cli_metadata.mjs` when upgrading cf.

Before enrollment, discovery sends an empty JSON object to `POST /sync/enroll` and requires HTTP 400 with `invalid_request`. Enrollment uses an R2 challenge, a one-time `NACHO_BOOTSTRAP_TOKEN` for deployments without R2, or a pairing code. The desktop verifies `/health` with the issued device token before saving the connection.

Account sync stores plaintext JSON, including portable provider and GitHub credentials. The combined portable keys and values must stay below 50,000 bytes. Plugin reconciliation uses the local signed repository installer. Unavailable installs remain pending until a later pull. Worker secrets, device tokens, WASM binaries, local checkout paths, and transient navigation state stay outside the profile.
