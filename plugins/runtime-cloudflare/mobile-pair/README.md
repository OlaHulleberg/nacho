# Pair Nacho Android with your Worker

Run this helper on the account owner's computer, **not on the phone**. It creates
one five-minute enrollment challenge for an existing R2-backed Nacho Worker.
It does not deploy anything, change Worker secrets, or handle the device token.

## Issue a code

Use Python 3.8+ (standard library only) and an authenticated Cloudflare
[`cf`](https://www.npmjs.com/package/cf) CLI on PATH. Like the desktop
runtime, use a stable 1.x release starting at 1.2.0 (including 1.3.0).
You need to be able to list the account, read Worker metadata and put objects
in its private `nacho-storage` bucket. No-R2/bootstrap deployments and custom
domains are not supported.

1. Check `cf --version` and `cf auth whoami --json` on the trusted desktop.
   Choose the account ID and confirm the Worker URL against your existing
   Nacho connection. Keep the computer clock accurate.
2. In a private, unrecorded terminal in this directory, replace both values:

   ```sh
   python3 pair.py --origin https://nacho-host-cf.YOUR-SUBDOMAIN.workers.dev --account-id YOUR_32_HEX_ACCOUNT_ID
   ```

3. For scanning, add `--qr` to the command above to display the **same
   payload** using local `qrencode` via stdin. Use a UTF-8 terminal wide
   enough to avoid wrapping. On Android, tap **Scan QR code** and include
   the full border in the frame. Alternatively, open **Other ways to pair**
   to paste the full single-line JSON or import a saved QR image.

**Anyone with the code can enroll a device with account access.** Verify the
origin on the phone, too. Never use a web QR service, synced clipboard or
public log. Clear scrollback, the clipboard and any images afterwards.
The helper refuses redirected stdout and displays nothing usable until the
upload succeeds. If pairing fails or expires, check the device list before
issuing a new code.

## What gets sent

- The helper runs `cf` in a private temporary directory. It pins
  `CLOUDFLARE_ACCOUNT_ID` (rejecting a conflicting value), sets
  `CLOUDFLARE_AUTH_PROFILE=default`, and ignores `CF_ACCOUNT_ID` and
  `CF_API_TOKEN`. Like desktop Nacho, it respects `CLOUDFLARE_API_TOKEN`
  if already set. Never pass credentials on the command line.
- It checks account membership, the `nacho-host-cf` workers.dev URL and
  the `NACHO_SESSION` / `NACHO_STORAGE` bindings. When `cf workers get`
  omits bindings, it looks up the one version serving 100% of traffic,
  not the latest upload. Unverified metadata stops pairing.
- The only write is `cf r2 objects put` at `nacho/enroll/<challenge_id>`.
  The object contains only `nonce_sha256` (lowercase SHA-256 hex of the
  nonce) and `expires_at_ms` (Unix milliseconds, five minutes from issue).
- The JSON or QR contains exactly `{"origin":"https://…","challenge_id":"…","nonce":"…"}`.
  The phone posts **only** `device_name`, `challenge_id` and `nonce` to
  [`POST /sync/enroll`](../worker/prebuilt/README.md#enrollment) at that
  origin. The Worker deletes the proof before checking it and prevents replay.
  Only the phone receives the new device token.

## Cancel or revoke

**Unused code:** delete just `nacho/enroll/<challenge_id>` in the selected
account's `nacho-storage` R2 bucket. Use the ID in the JSON or the object
key shown alongside the QR. Unused expired objects may remain but cannot
enroll. Issuing another code does **not** cancel earlier ones.

**Enrolled phone or leaked code:** expiry and object deletion do not revoke
a device. From another trusted enrolled desktop, use
[`service.runtime.cloudflare`](../PROFILE_SYNC.md):

1. Call `list_devices` with `{}`. Check `device_id`, `name` and `created_at_ms`
   for the phone and any unexpected devices. Don't rely on the name alone.
2. Call `revoke_device` with `{"device_id":"dev_…"}` for each affected ID.
3. List devices again and verify `revoked_at_ms` is set for each ID.

These methods use the enrolled desktop’s existing authentication for
`GET /sync/devices` and `POST /sync/devices/revoke`. Do not copy a desktop
token to the phone.

Run `python3 -B -m unittest -v` in this directory for offline tests. They use
temporary fake CLIs, not your profile or any network services.
