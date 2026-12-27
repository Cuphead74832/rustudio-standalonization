#!/usr/bin/env bash
# Build the Mac standalone Client template: a universal (Apple Silicon
# + Intel) Mach-O player binary at dist/templates/mac-client.
#
# There is no Mac Server template (Mac standalones are Client-only,
# always a single-file .app; the export assembles the bundle and
# ad-hoc signs it after appending the payload).
#
# Two ways to run this:
#   1. On a Mac (the supported path, and what CI does): Xcode command
#      line tools provide the Darwin SDK, lipo and codesign.
#   2. Cross from Linux: requires a Darwin SDK you obtained yourself
#      (SDKROOT=/path/to/MacOSX.sdk) plus clang + ld64.lld. This
#      script never downloads an Apple SDK from unofficial sources;
#      without SDKROOT on a non-Mac host it stops and says so.
#
# Prereqs: rustup targets x86_64-apple-darwin aarch64-apple-darwin.
set -euo pipefail
cd "$(dirname "$0")/../.."
ROOT=$(pwd)
OUT="${1:-dist/templates}"
mkdir -p "$OUT"
export MACOSX_DEPLOYMENT_TARGET="${MACOSX_DEPLOYMENT_TARGET:-11.0}"

for t in x86_64-apple-darwin aarch64-apple-darwin; do
  rustup target add "$t" >/dev/null 2>&1 || true
done

if [ "$(uname -s)" = "Darwin" ]; then
  # Native: Xcode SDK + lipo.
  for t in x86_64-apple-darwin aarch64-apple-darwin; do
    cargo build --release --locked --target "$t" -p rustudio-player
  done
  lipo -create \
    target/x86_64-apple-darwin/release/rustudio-player \
    target/aarch64-apple-darwin/release/rustudio-player \
    -output "$OUT/mac-client"
  strip "$OUT/mac-client" 2>/dev/null || true
  # Ad-hoc sign the template itself (Apple Silicon refuses unsigned
  # code). Export re-signs after appending the payload, since the
  # append invalidates this signature.
  codesign --force --sign - "$OUT/mac-client"
  codesign --verify --strict "$OUT/mac-client" || true
  file "$OUT/mac-client" || true
  echo "built: $OUT/mac-client (universal, ad-hoc signed)"
  exit 0
fi

# Cross from Linux/other: needs a user-supplied Darwin SDK.
if [ -z "${SDKROOT:-}" ] || [ ! -d "${SDKROOT:-}" ]; then
  echo "error: building the Mac template on $(uname -s) needs a Darwin SDK." >&2
  echo "Set SDKROOT=/path/to/MacOSX.sdk (from your own Xcode installation)" >&2
  echo "with clang + ld64.lld on PATH, or run this script on a Mac / in CI" >&2
  echo "(.github/workflows/standalone-templates.yml, macos-latest job)." >&2
  echo "This script does not download Apple SDKs from unofficial sources." >&2
  exit 1
fi
command -v clang >/dev/null || { echo "error: clang not found" >&2; exit 1; }
command -v ld64.lld >/dev/null || { echo "error: ld64.lld not found (install lld)" >&2; exit 1; }

for t in x86_64-apple-darwin aarch64-apple-darwin; do
  case "$t" in
    x86_64-*)  CLANG_TARGET="x86_64-apple-darwin${MACOSX_DEPLOYMENT_TARGET}" ;;
    aarch64-*) CLANG_TARGET="arm64-apple-darwin${MACOSX_DEPLOYMENT_TARGET}" ;;
  esac
  # clang drives ld64.lld against the supplied SDK sysroot.
  RUSTFLAGS="-C linker=clang -C link-arg=--target=$CLANG_TARGET -C link-arg=-fuse-ld=lld -C link-arg=--sysroot=$SDKROOT -C link-arg=-mmacosx-version-min=$MACOSX_DEPLOYMENT_TARGET" \
    cargo build --release --locked --target "$t" -p rustudio-player
done

# Universal binary: llvm-lipo when available, else ship the arm64
# slice only and say so (Intel Macs then cannot run the export).
if command -v llvm-lipo >/dev/null; then
  llvm-lipo -create \
    target/x86_64-apple-darwin/release/rustudio-player \
    target/aarch64-apple-darwin/release/rustudio-player \
    -output "$OUT/mac-client"
  echo "built: $OUT/mac-client (universal, unsigned; export ad-hoc signs the .app)"
else
  cp target/aarch64-apple-darwin/release/rustudio-player "$OUT/mac-client"
  echo "warning: llvm-lipo not found; $OUT/mac-client is arm64-only" >&2
fi
chmod +x "$OUT/mac-client"
# Cross-built templates are unsigned; the export signs the finished
# .app with codesign (on a Mac) or rcodesign (elsewhere) after the
# payload append, and warns when neither is available.
echo "note: template is unsigned until export-time ad-hoc signing"
