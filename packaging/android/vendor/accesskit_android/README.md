# Android event fixes for AccessKit 0.7.5

The Android Cargo workspace alone patches `accesskit_android`. The pinned
[gpui-mobile](https://github.com/itsbalamurali/gpui-mobile/blob/a6d4262a4d2b5cb75faf609b9e325e4df08f78c4/Cargo.toml)
requires exactly 0.7.5 with `embedded-dex` and shares AccessKit 0.24 types with
GPUI 0.3. The fixed 0.9.1 adapter uses AccessKit 0.25. Remove the patch and
this directory (including the notice copy in build.sh) when the mobile backend
accepts a compatible fixed release.

Only these upstream changes are applied to the
[0.7.5 sources](https://github.com/AccessKit/accesskit/tree/c88605b96d04431f9c3c792464a0f2f253480e94/platforms/android):

* [#800](https://github.com/AccessKit/accesskit/commit/4897f1325fad0217c99a80bf772e22266fc203b4):
  skip dispatch when the host no longer has a parent.
* [#803](https://github.com/AccessKit/accesskit/commit/c4e9eebcf3f1f3248e58f12e67f51d2ace91e895):
  check Android's current accessibility manager state before raising a batch.
  The surrounding consumer import stays at 0.7.5's `Node, NodeId`.
* [#813](https://github.com/AccessKit/accesskit/commit/115887d84f0254cfcad1d9a79d93bba1fde79e75):
  subtract one **after** converting UTF-16 lengths to signed indices, so
  transitions to or from an empty string can use the -1 sentinel.

The manifest is reduced to the original library dependencies and feature,
with publishing disabled. Rust line comments are omitted per repository rules;
copyright and license notices are collected in [NOTICE.txt](NOTICE.txt) and
shipped in the APK. The Java source and its embedded delegate DEX are unchanged.

To audit against the published crate, run here (not part of the build):

```sh
tmp=$(mktemp -d)
curl -fsSL https://static.crates.io/crates/accesskit_android/accesskit_android-0.7.5.crate -o "$tmp/upstream.crate"
echo "8e27dedd5e1932e1f52fedcde681bc2ae4213df53bad5b295103aa36b1d0ffb6  $tmp/upstream.crate" | sha256sum -c -
tar -xzf "$tmp/upstream.crate" -C "$tmp" --strip-components=1
cmp "$tmp/classes.dex" classes.dex
diff -r "$tmp/java" java
sed -i '/^[[:space:]]*\/\//d' "$tmp"/src/*.rs
sed -i '1{/^$/d;}' "$tmp"/src/*.rs
diff -ru "$tmp/src" src
```

Expect only the above hunks in `event.rs` and `util.rs`. No build-time download,
patcher or modification to Cargo's registry is needed.

## Regression checks

On an API 35 emulator, connect UiAutomation and query the active window until
**Paste pairing code** and **Import QR image** are present. Disconnect, trigger
a UI update, background/restore the app, and reconnect. Verify the same PID
and both controls. With a focused, empty GPUI editor and IME open, keep the
client attached while inserting X, deleting it, inserting Y and deleting it.
Expect four text-change events and no panic. Disconnect and edit again to check
the stale-event path. Use a test editor or test account, not a real message.
