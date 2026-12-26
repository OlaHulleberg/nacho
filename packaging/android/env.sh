#!/usr/bin/env bash
# Source before running Cargo commands for Android on a Linux x86_64 builder.
: "${ANDROID_HOME:?Set ANDROID_HOME to your Android SDK}"
NDK=${ANDROID_NDK_HOME:-$ANDROID_HOME/ndk/28.2.13676358}
TOOLS="$NDK/toolchains/llvm/prebuilt/linux-x86_64/bin"
export BINDGEN_EXTRA_CLANG_ARGS_aarch64_linux_android="--sysroot=$TOOLS/../sysroot --target=aarch64-linux-android26"
export CC_aarch64_linux_android="$TOOLS/aarch64-linux-android26-clang"
export CXX_aarch64_linux_android="$TOOLS/aarch64-linux-android26-clang++"
export AR_aarch64_linux_android="$TOOLS/llvm-ar"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$CC_aarch64_linux_android"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_RUSTFLAGS="-C link-arg=-Wl,-z,max-page-size=16384"
