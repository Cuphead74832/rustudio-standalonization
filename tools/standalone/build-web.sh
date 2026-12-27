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
# The exporter patches the per-session payload key into a slot inside
# the wasm (marker + 64 zero share bytes + sentinel tail; see
# crates/rustudio-standalone/src/payload.rs). A template without a
# patchable slot cannot be exported at all, and this exact failure
# shipped once because nothing reachable referenced the standalone
# crate, so the linker eliminated it. Verify the shipped bytes, not
# the source: fail the build rather than produce a broken template.
command -v python3 >/dev/null || {
  echo "error: python3 not found; cannot verify the payload key slot" >&2
  echo "       in the built wasm template." >&2
  exit 1
}
python3 - "$OUT/player_bg.wasm" <<'PY'
import sys

data = open(sys.argv[1], "rb").read()
marker = b"RUSTUDIO-STANDALONE-KEY-SLOT-V2!"
sentinel = b"KEY-SLOT-END-V2!"
offsets = []
start = 0
while True:
    i = data.find(marker, start)
    if i < 0:
        break
    offsets.append(i)
    start = i + 1
patchable = [
    i for i in offsets
    if data[i + 96:i + 96 + len(sentinel)] == sentinel
    and data[i + 32:i + 96] == bytes(64)
]
if not patchable:
    print(
        "error: built wasm has no patchable payload key slot "
        f"(marker occurrences: {len(offsets)}, with sentinel tail and "
        "zero shares: 0). The standalone crate was probably "
        "dead-code-eliminated; check the key slot anchor call in "
        "crates/rustudio-web/src/main.rs.",
        file=sys.stderr,
    )
    sys.exit(1)
print(f"payload key slot verified at wasm offset {patchable[0]} "
      f"({len(patchable)} patchable)")
PY
grep -q "rustudio_standalone_key_slot_anchor" "$OUT/player.js" || {
  echo "error: web glue lost the rustudio_standalone_key_slot_anchor" >&2
  echo "       export; the key slot anchor did not survive wasm-bindgen." >&2
  exit 1
}
ls -lh "$OUT"
echo "built: $OUT (web-client template: player_bg.wasm + player.js)"
