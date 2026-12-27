# Releasing Nacho for Android

[Android Release](../.github/workflows/android-release.yml) automatically publishes an arm64 APK when the repository owner pushes Android-relevant changes to protected `main`. It updates one **public, non-prerelease** GitHub Release, [android-latest](https://github.com/OlaHulleberg/nacho/releases/tag/android-latest). The stable download URLs are:

- [Nacho-arm64.apk](https://github.com/OlaHulleberg/nacho/releases/download/android-latest/Nacho-arm64.apk)
- [Nacho-arm64.apk.sha256](https://github.com/OlaHulleberg/nacho/releases/download/android-latest/Nacho-arm64.apk.sha256)

Do not use `/releases/latest` for Android. Creation and updates explicitly set `make_latest: "false"` so the repository’s Latest designation stays with desktop. This workflow does not publish a desktop manifest, change another release or distribute through a store.

## Compatibility gate

The target Worker must support API 6 and advertise `account_sync_v1`. The APK workflow does not deploy the Worker. Before merging, complete the [shared renderer and paired-device acceptance checks](../packaging/android/README.md#parity-checks-and-limits). Exercise legacy credential migration, offline warm boot, sign-out, authenticated revocation and the APK self-updater.

## Before the first release

1. Protect `main` in the public `OlaHulleberg/nacho` repository. Review the workflow, packaging scripts and locked dependencies before merging. Reserve `android-latest` for this workflow. The repository must permit a mutable rolling release and allow the publishing job’s `GITHUB_TOKEN` to write contents.
2. Create a separate [GitHub environment](https://docs.github.com/en/actions/how-tos/deploy/configure-and-manage-deployments/manage-environments) named **android-release**. Allow only the **branch** `main` (no tags), and disable protection-rule bypass. For a solo owner, leave required reviewers unset. All jobs require both `github.actor` and `github.triggering_actor` to match `github.repository_owner`. You can add required reviewers later. Never put signing material in repository or organization secrets or the desktop environment.
3. Use the existing app signing key for every update to `app.getnacho.android`. Only for a **new** app, generate one on an offline, trusted machine, outside the checkout. Keep encrypted, recoverable backups of the keystore, alias and passwords. Losing the key breaks upgrades.

   ```sh
   umask 077
   keytool -genkeypair -keystore nacho-android.p12 -storetype PKCS12 \
     -alias nacho -keyalg RSA -keysize 4096 -validity 10000
   keytool -list -v -keystore nacho-android.p12 -alias nacho
   ```

4. Configure these values **only** in `android-release`:

   | Type | Name | Value |
   | --- | --- | --- |
   | Secret | `ANDROID_KEYSTORE_BASE64` | Base64 of the binary keystore, single line. Encode locally; treat the result as the private key. |
   | Secret | `ANDROID_KEYSTORE_PASSWORD` | Keystore password |
   | Secret | `ANDROID_KEY_ALIAS` | Signing alias (`nacho` above) |
   | Secret | `ANDROID_KEY_PASSWORD` | Private key password (same as store password for the PKCS12 example) |
   | Variable | `ANDROID_SIGNING_CERT_SHA256` | SHA-256 of the **signer certificate**, 64 lowercase hex digits, no colons, from the trusted `keytool` output |

   Independently record the public fingerprint for reviewers and users. Do not derive the pin from the APK being released or change it to bypass a mismatch.

## Cut and check a release

For a manual run, choose **Actions → Android Release → Run workflow** on **main**. The `publish` input defaults to `true`. Uncheck it to get only a signed APK artifact (GitHub sign-in required, retained for 7 days) without updating the public release.

1. The workflow checks out the event SHA with read-only permissions. It uses the root Rust toolchain, `aarch64-linux-android`, SDK 35, Build Tools 35.0.0 and NDK 28.2.13676358. `packaging/android/build.sh release` produces only `unsigned.apk`. [The Android compile check](../.github/workflows/ci.yml) runs separately on relevant pull requests, with no release environment or signing secrets.
2. The signing job runs on a fresh runner without checkout or repository permissions. It checks the package, compares the keystore certificate with the pin, signs, removes the temporary keystore and verifies the signed APK. Only a separate job can write releases; it checks the signing job’s digest before uploading the APK and its checksum.
3. Download both files from the links above while signed out, into the same directory. With Android Build Tools 35.0.0 on `PATH`, run:

   ```sh
   sha256sum -c Nacho-arm64.apk.sha256
   apksigner verify --verbose --print-certs Nacho-arm64.apk
   zipalign -c -P 16 4 Nacho-arm64.apk
   aapt dump badging Nacho-arm64.apk
   ```

   Compare the single signer’s certificate SHA-256 with the independent pin, not the APK checksum. Expect package `app.getnacho.android`, only `arm64-v8a`, and the run’s version name and code. Check that the repository’s Latest release has not changed to Android.

## Updates and recovery

The workflow’s [run number](https://docs.github.com/en/actions/reference/workflows-and-actions/contexts#github-context) is the positive Android `versionCode` (maximum 2,100,000,000); `versionName` is `0.1.<run number>`. Keep the workflow at `.github/workflows/android-release.yml` so `github.run_number` continues to increase. The global `android-latest` queue (`cancel-in-progress: false`) lets the active run finish but coalesces intermediate commits by replacing pending runs. Gaps are harmless.

Every publication must exceed the `versionCode:` line in the release notes. Preserve that line. If migrating an existing channel, first verify the installed APK’s signer and highest shipped code, and adapt the sequence to exceed it before dispatching. Never lower the recorded code.

The first release is a draft until all three assets are ready. Updates stage the APK, checksum and [latest.json](https://github.com/OlaHulleberg/nacho/releases/download/android-latest/latest.json) as `.next`, verify GitHub’s SHA-256 digests and reserve the new code before replacing the live assets (manifest last). GitHub asset renames are not atomic; a client seeing a checksum mismatch should retry both downloads. A failed swap attempts to restore the old names. After an interruption, inspect the release, fix the cause and **start a new dispatch**; it handles leftover `.next` and `.previous` assets. Re-running a run whose `publish` job already reserved `versionCode:` fails with `Refusing a stale versionCode` because the run number stays the same. To roll back the app, revert the change on reviewed `main` and release again with a higher code. The release notes identify the build commit; the rolling tag is not moved on every update.
