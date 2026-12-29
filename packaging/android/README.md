# Nacho Android · shared GPUI client (draft, not for release)

After pairing, Android mounts the same [NachoApp](../../crates/nacho-gpui/src/app/mod.rs) and [primitive renderer](../../crates/nacho-gpui/src/ui_renderer.rs) used on desktop. Android enables the GPUI `mobile` feature rather than `desktop`.

- [Cloud-only host](src/app/host.rs): the in-process kernel runs the UI plugins, Wasmtime and account sync. UI actions and snapshots stay on the phone. RPC notifications wake the renderer; execution stays in the Cloud. No local runtime, desktop shell or voice plugins ship.
- [Cloud client](../../plugins/runtime-cloudflare/mobile): handles QR pairing and authenticated Worker compatibility checks.
- [Layout](../../crates/nacho-gpui/src/render_layout/responsive.rs): the same GPUI window switches to one pane below 960 logical pixels and compact controls below 600. Plugins mark panes, supply their labels and [set size and reflow rules](../../docs/ui-client-context.md#change-layout-without-changing-identity). Portrait and landscape use the same conversation header. Open the menu for a full-height thread drawer or use the contextual tools button for the workbench. Navigation changes which parts are visible, not the underlying thread, plugin actions, palette or draft identity.
- [Plugin client context](../../docs/ui-client-context.md): Android reports `android`, `mobile` and `touch` even in a wide window. The coarse viewport class changes with the usable logical width; desktop uses the same breakpoints.
- [Platform adapter](src/app/backend.rs): [gpui-mobile](https://github.com/itsbalamurali/gpui-mobile/tree/a6d4262a4d2b5cb75faf609b9e325e4df08f78c4) supplies the Android backend, IME, clipboard and document picker. Java glue reports keyboard overlap and whether the Activity is resumed **and** focused. Its signal drives the existing GPUI refresh loop instead of relying on a new surface to emit a window activation callback. The optional embedded-view factories are not packaged.

## Startup and recovery

- Fresh pairing adopts the device into the runtime and starts profile sync. A ready saved runtime opens immediately, even offline. A legacy login without a device ID needs one online start to resolve the current device. Restart after transient errors; offline and permission failures preserve the login.
- Sign-out or a matching authenticated HTTP 401 removes the login, SQLite profile (including WAL and SHM) and files, keeping the Wasm cache. Signing out does not revoke the remote device.

## Connect

1. Use an R2-backed Nacho Cloud account. On an enrolled desktop with the Cloudflare `cf` CLI signed in, open **Settings → Updates → Check now**. Under **Runtime & tools**, choose **Update** next to **Cloudflare Worker** if available. Wait for the update to finish before generating a code. The Worker must advertise `account_sync_v1` in its authenticated `/health` response; API 6 alone is not sufficient. Installing the APK does not update the Worker.
2. Configure providers or remote harnesses on desktop. Open the bottom-left account menu and choose **Devices → Show QR code for pairing**. On older desktops, follow the [pairing helper instructions](../../plugins/runtime-cloudflare/mobile-pair/README.md#issue-a-code), install `qrencode`, and add `--qr` to the command to display a five-minute, single-use code.
3. On the phone, choose **Scan QR code** and allow camera access. Fit the full code inside the frame. Verify that the HTTPS origin matches your desktop **before** tapping **Pair device**. If you cannot use the camera, choose **Other ways to pair → Paste pairing code** with the full JSON (`origin`, `challenge_id`, `nonce`) or **Import QR image** with a saved screenshot. Never use an API key, bootstrap token or device secret. Clear the clipboard and delete saved images afterwards.
4. Use the menu to search and switch threads, **…** for thread actions, or the profile at the bottom for Settings. The pencil starts a new thread. Check history before resending after an interruption: a request may have reached the server. Reconnecting does not replay the action.
5. Use Android **Back** to dismiss the keyboard, menus and dialogs, or return to the previous pane. After choosing a thread from **Threads**, Back returns to the drawer once. Back closes the drawer and, at the root, backgrounds Nacho without signing out.
6. Choose **Sign out of Nacho…** at the bottom of **Settings** (or the **Settings** sidebar on wide screens) or below **Retry** if Nacho can’t connect at startup, then confirm. Back or **Cancel** keeps you signed in. Signing out deletes the local login, not remote history. Follow [device revocation](../../plugins/runtime-cloudflare/mobile-pair/README.md#cancel-or-revoke) separately for lost devices or exposed codes. If a matching authenticated device request returns HTTP 401, Nacho forgets that login and returns to pairing. Offline errors and HTTP 403 do not erase a session.

The Worker origin, device ID and token are saved in mode-0600 `device.json` and the runtime config in `nacho/nacho.sqlite` in private app storage. Backups and transfer are disabled. This is sandbox protection, not a hardware-backed keystore. The protocol client disallows redirects, plaintext origins and automatic POST retries.

## Build and verify locally

Linux x86-64, repository Rust toolchain, a JDK, Android SDK and standard `zip`, Python 3 and Bash tools are required. Run from the repository root with `ANDROID_HOME` set. If overriding `ANDROID_NDK_HOME`, use the same NDK revision.

```sh
rustup target add aarch64-linux-android
sdkmanager "platforms;android-35" "build-tools;35.0.0" "ndk;28.2.13676358"
export ANDROID_NDK_HOME="$ANDROID_HOME/ndk/28.2.13676358"
packaging/android/build.sh debug
apk="${CARGO_TARGET_DIR:-packaging/android/target}/apk/debug/Nacho-debug.apk"
"$ANDROID_HOME/build-tools/35.0.0/apksigner" verify --verbose "$apk"
"$ANDROID_HOME/build-tools/35.0.0/zipalign" -c -P 16 4 "$apk"
"$ANDROID_HOME/build-tools/35.0.0/aapt" dump badging "$apk"
adb install -r "$apk"
adb shell am start -n app.getnacho.android.debug/app.getnacho.android.NachoActivity
```

ARM64 only, min API 26 / target 35. The separate debug package uses a local disposable development key. Use hardware with a working wgpu driver. For emulation, use an API 35 Google APIs system image with arm64 translation and `-gpu lavapipe`; some SwiftShader versions crash compiling wgpu shaders. The `release` build produces **only an unsigned APK**. See [protected signing and publication](../../docs/android-release.md).

Both packages are standalone Cargo workspaces with checked-in lockfiles. For desktop version bumps, use `scripts/bump-version.sh desktop` and commit both the desktop and Android lockfiles. A manual change to the local `nacho-gpui` version also requires updating its entry in both locks. No Android SDK is needed for the host tests.

```sh
for project in plugins/runtime-cloudflare/mobile packaging/android; do
  (cd "$project" && cargo fmt --check && cargo clippy --locked --all-targets -- -D warnings && cargo test --locked)
done
source packaging/android/env.sh
cargo clippy --manifest-path packaging/android/Cargo.toml --locked --target aarch64-linux-android --lib -- -D warnings
```

## Parity checks and limits

Run the real plugin/GPUI resize test from the repository root, with desktop GPUI build dependencies installed:

```sh
cargo test --manifest-path crates/nacho-gpui/Cargo.toml --locked --test viewport
cargo test --manifest-path crates/nacho-gpui/Cargo.toml --locked
cargo test --manifest-path plugins/runtime-cloudflare/worker/Cargo.toml --locked
```

The viewport test uses an in-process test host, not a deployed Worker. It selects a populated thread, scrolls away from the tail, edits the real composer, resizes across phone, keyboard, landscape and desktop widths, then changes the theme via the plugin action at both widths. It checks the painted canvas, transcript anchor, selected thread and draft identity. Run `cargo test --manifest-path crates/nacho-gpui/Cargo.toml --locked --no-default-features --features mobile --test mobile_viewport` for the Cloud-only host, drawer, Back and IME checks. Android CI requires GPUI, host, kernel and Wasmtime while rejecting desktop capabilities.

To check picker recovery, open an existing thread without a saved model override on two devices. Enter an unsent draft on Android, open the image picker, and send a message from the other device. Select an image. Repeat with Cancel and with Home/foreground. Verify the resumed view shows each synced reply and preserves the draft and image. Send once and check that exactly one message appears with the image, and both devices still expose Send and attachments without reselecting the model.

Before release, separately validate an enrolled Worker and a physical ARM64 device: two devices with independent selections, create/switch/archive, configured model, image, streamed response, steer/stop, approval, resume, sign-out and revocation. Check portrait and landscape with the IME open. A desktop driver alone does not establish Worker parity.

Camera access is optional and requested only on **Scan QR code**. Camera2 supplies a bounded square of luminance data to GPUI; the same oriented frame feeds the grayscale preview and the local QR decoder. Scanning saves no frames and sends no requests. Cancel, Back, leaving the app or reading a code closes the camera. Image import uses the system picker and needs no camera permission.

The portable renderer supports inline images when enabled by the plugin; downloads save to Downloads/Nacho on Android 10+ or the app-specific Downloads folder on Android 8–9 without storage permissions. Desktop file upload and microphone capture are not available. Drafts are in memory, not a persistent offline queue. No background service, push notifications, local execution, or deployment runs on the phone.
