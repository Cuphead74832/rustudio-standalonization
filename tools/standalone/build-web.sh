#!/usr/bin/env bash
# Build the Web standalone Client template: the wasm player bundle at
# dist/templates/web-client/ (player_bg.wasm + player.js glue).
#
# There is no Web Server template and no folder export: a Web
# standalone is one self-contained .html (wasm + glue + payload
# embedded base64 by the exporter), hosting disabled in its manifest
# (Play offline only, Connect greyed).
#
# Prereqs:
#   rustup target add wasm32-unknown-unknown
#   wasm-bindgen-cli matching the wasm-bindgen crate version
#     (cargo install wasm-bindgen-cli, or a prebuilt release binary)
#   wasi-sdk for the Luau C++ wasm build (WASI_SDK_PATH; CI installs
#     wasi-sdk 34.0 to ~/.local/wasi-sdk, see web-check.yml)
set -euo pipefail
cd "$(dirname "$0")/../.."
OUT="${1:-dist/templates/web-client}"

rustup target add wasm32-unknown-unknown >/dev/null 2>&1 || true
if [ -z "${WASI_SDK_PATH:-}" ] && [ -d "$HOME/.local/wasi-sdk" ]; then
  export WASI_SDK_PATH="$HOME/.local/wasi-sdk"
fi
if [ -z "${WASI_SDK_PATH:-}" ]; then
  echo "warning: WASI_SDK_PATH unset; the Luau C++ wasm build may fail" >&2
  echo "         (install wasi-sdk and set WASI_SDK_PATH to its root)" >&2
fi
command -v wasm-bindgen >/dev/null || {
  echo "error: wasm-bindgen CLI not found." >&2
  echo "Install the version matching Cargo.lock's wasm-bindgen crate:" >&2
  echo "  cargo install wasm-bindgen-cli" >&2
  echo "or unpack a prebuilt release from the wasm-bindgen GitHub releases." >&2
  exit 1
}

cargo build --release --locked --target wasm32-unknown-unknown -p rustudio-web

WASM="target/wasm32-unknown-unknown/release/rustudio-web.wasm"
[ -f "$WASM" ] || WASM=$(ls target/wasm32-unknown-unknown/release/*.wasm | head -n 1)
mkdir -p "$OUT"
# --target web: ES-module glue whose default init() accepts the wasm
# bytes directly, which is how the single-file .html boots it (the
# exporter embeds both files base64 and imports the glue from a Blob
# URL; no sibling files are fetched).
wasm-bindgen --target web --out-dir "$OUT" --out-name player "$WASM"
# The exporter only needs the module + glue; drop the .d.ts noise.
rm -f "$OUT"/*.d.ts
# The single-file .html imports the glue from a Blob URL, so the glue
# must not import sibling files (wasm-bindgen snippets/): fail loudly
# if a future inline_js addition breaks that.
if [ -d "$OUT/snippets" ] || grep -qE "from ['\"]\./" "$OUT/player.js"; then
  echo "error: web glue imports sibling files (snippets/); the single-file" >&2
  echo "       .html export cannot resolve them. Remove inline_js usage." >&2
  exit 1
fi
ls -lh "$OUT"
echo "built: $OUT (web-client template: player_bg.wasm + player.js)"
