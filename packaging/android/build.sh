#!/usr/bin/env bash
# Build the native library and package only GPUI's platform adapters. No Gradle/JVM UI.
set -euo pipefail
cd "$(dirname "$0")"
source ./env.sh
mode=${1:-debug}
args=()
package=app.getnacho.android
case "$mode" in
    debug) package+=.debug ;;
    release) args+=(--release) ;;
    *) echo "usage: $0 [debug|release]" >&2; exit 2 ;;
esac
target=aarch64-linux-android
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target}"
out="$(realpath -m "$CARGO_TARGET_DIR")/apk/$mode"
tools="$ANDROID_HOME/build-tools/35.0.0"
platform="$ANDROID_HOME/platforms/android-35/android.jar"
version=${VERSION_NAME:-0.1.0-dev}
code=${VERSION_CODE:-1}
[[ "$code" =~ ^[1-9][0-9]{0,9}$ && "$code" -le 2100000000 ]] || exit 2
cargo build --locked --lib --target "$target" "${args[@]}"
src=$(cargo metadata --filter-platform "$target" --format-version 1 --locked | python3 -c '
import json, pathlib, sys
p, = [pkg for pkg in json.load(sys.stdin)["packages"] if pkg["name"] == "gpui-mobile"]
print(pathlib.Path(p["manifest_path"]).parent / "src")
')
mkdir -p "$out"
work=$(mktemp -d "$out/build.XXXXXX")
trap 'rm -rf "$work"' EXIT
mkdir -p "$work"/{classes,res/drawable-nodpi,lib/arm64-v8a}
cp -R res/xml "$work/res/"
cp vendor/accesskit_android/NOTICE.txt "$work/accesskit-notice.txt"
cp ../../assets/nacho-logo.png "$work/res/drawable-nodpi/nacho.png"
cp "$CARGO_TARGET_DIR/$target/$mode/libnacho_android.so" "$work/lib/arm64-v8a/"
"$tools/aapt2" compile --dir "$work/res" -o "$work/res.zip"
"$tools/aapt2" link -I "$platform" --manifest AndroidManifest.xml \
    --rename-manifest-package "$package" --version-name "$version" --version-code "$code" \
    -o "$work/base.apk" "$work/res.zip"
javac -encoding UTF-8 -source 8 -target 8 -bootclasspath "$platform:$tools/core-lambda-stubs.jar" \
    -d "$work/classes" "$src"/android/java/dev/gpui/mobile/{GpuiInputActivity,GpuiPathPicker}.java \
    "$src/packages/clipboard/java/dev/gpui/mobile/GpuiClipboard.java" java/{ApkInstaller,FileDownloads,GpuiPlatformView,NachoActivity,QrCamera}.java
jar cf "$work/classes.jar" -C "$work/classes" .
"$tools/d8" --min-api 26 --lib "$platform" --output "$work" "$work/classes.jar"
(cd "$work"; zip -q -0 base.apk classes.dex lib/arm64-v8a/libnacho_android.so accesskit-notice.txt)
"$tools/zipalign" -f -P 16 4 "$work/base.apk" "$out/unsigned.apk"
if [[ $mode == release ]]; then
    echo "$out/unsigned.apk"
    exit 0
fi
# Debug installs have a different package ID and never use a production key.
if [[ ! -f "$out/debug.jks" ]]; then
    keytool -genkeypair -keystore "$out/debug.jks" -alias androiddebugkey -keyalg RSA \
        -storepass android -keypass android -dname 'CN=Android Debug' -validity 3650
fi
apk="$out/Nacho-debug.apk"
"$tools/apksigner" sign --v4-signing-enabled false --ks "$out/debug.jks" --ks-pass pass:android --out "$apk" "$out/unsigned.apk"
"$tools/apksigner" verify "$apk"
echo "$apk"
