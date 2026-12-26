#!/usr/bin/env bash
# Assemble the Windows studio package with all standalone templates.
# Prereqs (release builds):
#   cargo build --release -p rustudio -p rustudio-player
#   tools/standalone/build-windows.sh   # clang/lld + static runtime;
#   # default mingw GNU ld linking crashes before main (see that script)
set -euo pipefail
cd "$(dirname "$0")/../.."
OUT="${1:-dist/rustudio-standalonization-windows}"
WIN=target/x86_64-pc-windows-gnu/release
LIN=target/release
rm -rf "$OUT"
mkdir -p "$OUT/templates"
cp "$WIN/rustudio.exe" "$OUT/rustudio.exe"
cp "$WIN/rustudio-player.exe" "$OUT/templates/windows-client.exe"
cp "$WIN/rustudio-player.exe" "$OUT/templates/windows-server.exe"
cp "$LIN/rustudio-player" "$OUT/templates/linux-client"
cp "$LIN/rustudio-player" "$OUT/templates/linux-server"
chmod +x "$OUT/templates/linux-client" "$OUT/templates/linux-server"
# Windows binaries link the mingw runtime statically (build-windows.sh),
# so no libstdc++/libgcc/libwinpthread DLLs are shipped. Fail if that
# regresses instead of silently packaging a DLL-dependent exe.
for exe in "$OUT/rustudio.exe" "$OUT/templates/windows-client.exe"; do
  if x86_64-w64-mingw32-objdump -p "$exe" | grep -qiE 'DLL Name: (libstdc\+\+|libgcc|libwinpthread)'; then
    echo "ERROR: $exe imports a mingw runtime DLL; rebuild via tools/standalone/build-windows.sh" >&2
    exit 1
  fi
done
# Strip debug symbols from packaged copies (source builds keep theirs).
strip "$OUT/templates/linux-client" "$OUT/templates/linux-server" 2>/dev/null || true
x86_64-w64-mingw32-strip "$OUT/rustudio.exe" \
  "$OUT/templates/windows-client.exe" "$OUT/templates/windows-server.exe" 2>/dev/null || true
cp api-dump.json LICENSE README.md CREDITS.md \
   CHANGES-STANDALONIZATION.md STANDALONIZATION-PROGRESS.md "$OUT/"
cp tools/windows/install.ps1 tools/windows/install.cmd \
   tools/windows/uninstall.cmd "$OUT/" 2>/dev/null || true
[ -d plugins ] && cp -r plugins "$OUT/plugins"
cat > "$OUT/templates/templates.json" <<'JSON'
{
  "version": 1,
  "templates": [
    {"platform": "windows", "kind": "client", "file": "windows-client.exe"},
    {"platform": "windows", "kind": "server", "file": "windows-server.exe"},
    {"platform": "linux", "kind": "client", "file": "linux-client"},
    {"platform": "linux", "kind": "server", "file": "linux-server"}
  ],
  "note": "Client and Server templates are the same player binary; the exported payload profile decides menu vs headless server."
}
JSON
echo "packaged: $OUT"
find "$OUT" -maxdepth 2 -type f | sort
