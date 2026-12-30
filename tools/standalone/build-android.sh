#!/usr/bin/env bash
# Android standalone support is scrapped (lack of resources and heavy
# requirements) and commented out; this script no longer compiles it.
echo "Android standalone support is scrapped and commented out; not building." >&2
exit 1
# # Build the Android standalone Client template APK:
# # dist/templates/android-client.apk, carrying every ABI
# # (arm64-v8a, armeabi-v7a, x86_64, x86) in one APK.
# #
# # There is no Android Server template. The template APK is UNSIGNED
# # and carries placeholder identity (package
# # org.rustudio.standalone.template, label "Rustudio Standalone
# # Template"): the template carries NO game payload, contents or
# # game assets. At export time only, the studio injects the payload
# # as assets/standalone-payload.bin, copies the game's contents
# # under assets/contents/ and its assets under
# # assets/contents/gameasseting/, patches the payload key slot in
# # every native lib, rewrites package/label to the game's, sets
# # android:debuggable from the profile's Debug logs choice (the
# # template manifest carries it explicitly as "false" so the
# # exporter has the attribute to flip; off/default stays false and
# # run-as is denied, on flips it to true for testing), zipaligns,
# # and signs with that computer's own per-installation key (generated
# # on first studio start, renewed inside its last year). No shared or
# # debug key ever signs an exported game. Booting the bare template
# # opens the studio; an exported APK boots the game menu.
# #
# # Prereqs: JDK 17+ (javac/keytool), Android SDK with build-tools +
# # platform, Android NDK (ANDROID_SDK_ROOT/ANDROID_HOME,
# # ANDROID_NDK_HOME), rustup Android targets (added below).
# set -euo pipefail
# cd "$(dirname "$0")/../.."
# ROOT=$(pwd)
# OUT_DIR="${1:-dist/templates}"
# mkdir -p "$OUT_DIR"
# OUT_APK="$OUT_DIR/android-client.apk"
#
# SDK="${ANDROID_SDK_ROOT:-${ANDROID_HOME:-$HOME/Android/Sdk}}"
# [ -d "$SDK" ] || { echo "error: Android SDK not found at $SDK (set ANDROID_SDK_ROOT)" >&2; exit 1; }
# NDK="${ANDROID_NDK_HOME:-$(ls -1d "$SDK"/ndk/* 2>/dev/null | sort -V | tail -n 1)}"
# [ -n "$NDK" ] && [ -d "$NDK" ] || { echo "error: Android NDK not found under $SDK/ndk" >&2; exit 1; }
# BUILD_TOOLS=$(ls -1d "$SDK"/build-tools/* 2>/dev/null | sort -V | tail -n 1)
# [ -n "$BUILD_TOOLS" ] || { echo "error: Android build-tools not found under $SDK/build-tools" >&2; exit 1; }
# PLATFORM_DIR=$(ls -1d "$SDK"/platforms/android-* 2>/dev/null | sort -V | tail -n 1)
# ANDROID_JAR="$PLATFORM_DIR/android.jar"
# [ -f "$ANDROID_JAR" ] || { echo "error: android.jar not found under $SDK/platforms" >&2; exit 1; }
# command -v javac >/dev/null || { echo "error: javac not found (install JDK 17+)" >&2; exit 1; }
#
# HOST_TAG="linux-x86_64"
# [ "$(uname -s)" = "Darwin" ] && HOST_TAG="darwin-x86_64"
# TOOLCHAIN="$NDK/toolchains/llvm/prebuilt/$HOST_TAG/bin"
# API_LEVEL=28
# VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
# CORE_VERSION="${VERSION%%[-+]*}"
# IFS='.' read -r V_MAJ V_MIN V_PAT <<< "${CORE_VERSION:-0.8.0}"
# VERSION_CODE=$(( ${V_MAJ:-0} * 10000000 + ${V_MIN:-0} * 100000 + ${V_PAT:-0} * 1000 + 1 ))
#
# STAGE="target/android-template"
# rm -rf "$STAGE"
# mkdir -p "$STAGE/res" "$STAGE/assets/resources" "$STAGE/classes" "$STAGE/dex" "$STAGE/apk/lib"
#
# # 1. Native libs for every ABI.
# for ABI in arm64-v8a armeabi-v7a x86_64 x86; do
#   case "$ABI" in
#     arm64-v8a)   RUST_TARGET="aarch64-linux-android";   CLANG_PREFIX="aarch64-linux-android${API_LEVEL}";   ENV_KEY="aarch64_linux_android";   SYSROOT_TRIPLE="aarch64-linux-android" ;;
#     armeabi-v7a) RUST_TARGET="armv7-linux-androideabi"; CLANG_PREFIX="armv7a-linux-androideabi${API_LEVEL}"; ENV_KEY="armv7_linux_androideabi"; SYSROOT_TRIPLE="arm-linux-androideabi" ;;
#     x86_64)      RUST_TARGET="x86_64-linux-android";    CLANG_PREFIX="x86_64-linux-android${API_LEVEL}";    ENV_KEY="x86_64_linux_android";    SYSROOT_TRIPLE="x86_64-linux-android" ;;
#     x86)         RUST_TARGET="i686-linux-android";      CLANG_PREFIX="i686-linux-android${API_LEVEL}";      ENV_KEY="i686_linux_android";      SYSROOT_TRIPLE="i686-linux-android" ;;
#   esac
#   rustup target add "$RUST_TARGET" >/dev/null 2>&1 || true
#   echo "==> Building rustudio-android ($ABI / $RUST_TARGET)"
#   LINKER_VAR="CARGO_TARGET_$(echo "$RUST_TARGET" | tr 'a-z-' 'A-Z_')_LINKER"
#   env \
#     "CC_${ENV_KEY}=$TOOLCHAIN/${CLANG_PREFIX}-clang" \
#     "CXX_${ENV_KEY}=$TOOLCHAIN/${CLANG_PREFIX}-clang++" \
#     "AR_${ENV_KEY}=$TOOLCHAIN/llvm-ar" \
#     "${LINKER_VAR}=$TOOLCHAIN/${CLANG_PREFIX}-clang" \
#     cargo build -p rustudio-android --profile release-android --locked --target "$RUST_TARGET"
#   mkdir -p "$STAGE/apk/lib/$ABI"
#   cp "target/$RUST_TARGET/release-android/librustudio_android.so" \
#      "$STAGE/apk/lib/$ABI/librustudio_android.so"
#   if [ -x "$TOOLCHAIN/llvm-strip" ]; then
#     "$TOOLCHAIN/llvm-strip" --strip-unneeded "$STAGE/apk/lib/$ABI/librustudio_android.so"
#   fi
#   if "$TOOLCHAIN/llvm-readelf" -d "$STAGE/apk/lib/$ABI/librustudio_android.so" | grep -q "libc++_shared.so"; then
#     cp "$NDK/toolchains/llvm/prebuilt/$HOST_TAG/sysroot/usr/lib/$SYSROOT_TRIPLE/libc++_shared.so" \
#        "$STAGE/apk/lib/$ABI/libc++_shared.so"
#   fi
# done
#
# # 2. Manifest with placeholder identity the exporter rewrites.
# #    (Activity/service class names stay fully qualified as built;
# #    only the application id + label are placeholders.)
# python3 - "$ROOT/tools/android/AndroidManifest.xml" "$STAGE/AndroidManifest.xml" \
#   "$VERSION_CODE" "$VERSION" <<'PY'
# import re, sys
# src, dst, version_code, version = sys.argv[1:5]
# text = open(src).read()
# text = text.replace("@VERSION_CODE@", version_code).replace("@VERSION_NAME@", version)
# text = re.sub(r'package="[^"]*"', 'package="org.rustudio.standalone.template"', text, count=1)
# text = re.sub(r'android:label="[^"]*"', 'android:label="Rustudio Standalone Template"', text)
# open(dst, "w").write(text)
# PY
# # The exporter flips android:debuggable in the binary manifest from
# # the profile's Debug logs choice, so the template must carry the
# # attribute explicitly, as "false" (the safe default: run-as denied
# # unless an export opts into Debug logs). Fail the template build
# # rather than ship a template that cannot honor that choice.
# grep -q 'android:debuggable="false"' "$STAGE/AndroidManifest.xml" || {
#   echo "error: template manifest has no android:debuggable=\"false\" on <application>; the exporter needs it to flip for Debug logs exports" >&2
#   exit 1
# }
#
# # 3. Launcher icons (exporter replaces them with the profile icon).
# for spec in "mdpi 48" "hdpi 64" "xhdpi 128" "xxhdpi 128" "xxxhdpi 256"; do
#   set -- $spec
#   mkdir -p "$STAGE/res/mipmap-$1"
#   cp "assets/icons/rustudio-$2.png" "$STAGE/res/mipmap-$1/ic_launcher.png"
# done
#
# # 4. Bundled runtime resources the player engine needs. No game
# # contents/assets (export-time only, see header) and no studio
# # plugins in a standalone template.
# cp api-dump.json "$STAGE/assets/resources/api-dump.json"
#
# # 5. Java sources -> DEX.
# echo "==> Compiling Android Java sources -> classes.dex"
# # shellcheck disable=SC2046
# javac --release 11 -classpath "$ANDROID_JAR" -d "$STAGE/classes" \
#   $(find tools/android/java -name '*.java')
# "$BUILD_TOOLS/d8" --min-api "$API_LEVEL" --lib "$ANDROID_JAR" \
#   --output "$STAGE/dex" $(find "$STAGE/classes" -name '*.class')
#
# # 6. Link resources/assets/manifest, add dex + native libs, align.
# #    Deliberately NOT signed: signing happens per-computer at export.
# "$BUILD_TOOLS/aapt2" compile --dir "$STAGE/res" -o "$STAGE/res.zip"
# "$BUILD_TOOLS/aapt2" link \
#   -o "$STAGE/unaligned.apk" \
#   -I "$ANDROID_JAR" \
#   --manifest "$STAGE/AndroidManifest.xml" \
#   -A "$STAGE/assets" \
#   "$STAGE/res.zip"
# cp "$STAGE/dex/classes.dex" "$STAGE/apk/classes.dex"
# python3 - "$STAGE/unaligned.apk" "$STAGE/apk" <<'PY'
# import os, sys, zipfile
# apk_path, root = sys.argv[1], sys.argv[2]
# with zipfile.ZipFile(apk_path, "a", compression=zipfile.ZIP_DEFLATED) as zf:
#     for dirpath, _, filenames in os.walk(root):
#         for name in sorted(filenames):
#             full = os.path.join(dirpath, name)
#             zf.write(full, os.path.relpath(full, root))
# PY
# "$BUILD_TOOLS/zipalign" -f -p 4 "$STAGE/unaligned.apk" "$OUT_APK"
#
# # The template must not carry a payload or any game
# # contents/gameasseting: those are copied in at export time only.
# if unzip -l "$OUT_APK" | grep -qE 'assets/standalone-payload\.bin|assets/contents/'; then
#   echo "error: template APK contains payload/contents entries; they belong to export time only" >&2
#   exit 1
# fi
# echo "built: $OUT_APK (all ABIs, unsigned template, no payload/contents; export signs per-computer)"
# unzip -l "$OUT_APK" 2>/dev/null | grep -E 'lib/|classes.dex|AndroidManifest' || true
