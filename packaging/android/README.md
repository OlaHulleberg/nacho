# Nacho Android · Cloud beta

This is a native Rust GPUI client, not a local Nacho runtime. The [Cloud client](../../plugins/runtime-cloudflare/mobile) speaks the Worker protocol using `nacho-contracts`; execution, tools, providers and workspaces stay remote. The Android build pins [gpui-mobile](https://github.com/itsbalamurali/gpui-mobile/tree/a6d4262a4d2b5cb75faf609b9e325e4df08f78c4) for the platform, IME, clipboard and document picker. Its optional embedded-view factories are not packaged. The local Java glue reports keyboard overlap for edge-to-edge displays and accepts lifecycle calls for an empty set of embedded views.

## Connect

1. Start with a working R2-backed Nacho Cloud account and sync providers or connect remote harnesses on desktop. Follow the [desktop pairing helper](../../plugins/runtime-cloudflare/mobile-pair/README.md) to issue a five-minute, single-use code. Do not paste an API key, bootstrap token or device secret.
2. On the phone choose **Paste pairing code** with the full JSON (`origin`, `challenge_id`, `nonce`) or **Import QR image** with a local screenshot. Verify that the displayed HTTPS origin is your Worker **before** tapping **Pair device**. Clear the clipboard, terminal and any saved images afterwards.
3. Open or create a Cloud thread. Tap the model name or **Select model** to choose a synced model/account or a ready remote harness. If a saved selection cannot be matched safely, choose explicitly. Tap **Send**, use **Steer** or **Stop** during a turn, or **Refresh** to rejoin. Read pending approvals before responding. Check history before resending a recovered draft: an interrupted request may have reached the server.
4. **Sign out** deletes the local login, not remote history. Follow [device revocation](../../plugins/runtime-cloudflare/mobile-pair/README.md#cancel-or-revoke) separately for lost devices or exposed codes.

Pairing codes are not persisted. Only the Worker origin and device token are saved as a mode-0600 file in Android private internal storage, not in external storage or the APK. Backups and transfer are disabled. This is sandbox protection, not a hardware-backed keystore. Synced provider settings may contain keys; the client uses them in memory to identify configured accounts and does not include them in turn requests. Provider defaults come from the Worker’s provider plugin metadata at build time. HTTP redirects, plaintext transport and automatic POST retries are disabled.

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

Both packages are standalone Cargo workspaces with checked-in lockfiles. No Android SDK is needed for the host tests.

```sh
for project in plugins/runtime-cloudflare/mobile packaging/android; do
  (cd "$project" && cargo fmt --check && cargo clippy --locked --all-targets -- -D warnings && cargo test --locked)
done
source packaging/android/env.sh
cargo clippy --manifest-path packaging/android/Cargo.toml --locked --target aarch64-linux-android --lib -- -D warnings
```

## Beta limits

- QR import uses the system file picker, not a live camera. One PNG, JPEG or WebP image up to 5 MiB can be attached per message. No arbitrary files, audio capture or downloads; historical attachments show metadata.
- The transcript displays text, fenced code, bounded tool previews and highlighted diffs, not a full editor. It shows root history, not the full subagent tree. Only ordinary pending approval decisions are actionable, not questionnaires or plugin-specific UI actions.
- There is no background service, notification delivery, offline queue or durable draft cache. History refreshes on open, after a stream or on demand. Interrupted streams retry status and reattach without replaying the prompt. A phone disconnect does not stop a remote turn.
- No local agents, deployment, provider setup, workspace management or desktop plugin administration. Use desktop for these operations and to sync changed configuration.
