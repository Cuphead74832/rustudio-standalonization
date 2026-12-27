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
# Mac/Web/Android templates are built separately (build-mac.sh /
# build-web.sh / build-android.sh, or the standalone-templates CI
# workflow) into dist/templates/. Include each when present; absent
# ones are catalogued as not built with the reason, so the export UI
# can say exactly what is missing and how to build it.
EXTRA_TEMPLATES="${EXTRA_TEMPLATES:-dist/templates}"
for name in mac-client android-client.apk; do
  if [ -f "$EXTRA_TEMPLATES/$name" ]; then
    cp "$EXTRA_TEMPLATES/$name" "$OUT/templates/$name"
    chmod +x "$OUT/templates/$name" 2>/dev/null || true
    echo "included template: $name"
  else
    echo "template not built, catalogued as absent: $name"
  fi
done
if [ -d "$EXTRA_TEMPLATES/web-client" ]; then
  cp -r "$EXTRA_TEMPLATES/web-client" "$OUT/templates/web-client"
  echo "included template: web-client/"
else
  echo "template not built, catalogued as absent: web-client/"
fi
python3 - "$OUT/templates" <<'PY'
import json, os, sys
templates_dir = sys.argv[1]
rows = []
for platform, kind, file in [
    ("windows", "client", "windows-client.exe"),
    ("windows", "server", "windows-server.exe"),
    ("linux", "client", "linux-client"),
    ("linux", "server", "linux-server"),
    ("mac", "client", "mac-client"),
    ("web", "client", "web-client"),
    ("android", "client", "android-client.apk"),
]:
    built = os.path.exists(os.path.join(templates_dir, file))
    row = {"platform": platform, "kind": kind,
           "file": file if built else "", "built": built}
    if not built:
        row["reason"] = "template not built for this package"
    rows.append(row)
catalog = {
    "version": 1,
    "templates": rows,
    "note": "Client and Server templates are the same player binary where both "
            "exist; the exported payload profile decides menu vs headless "
            "server. Mac/Web/Android are Client-only.",
}
with open(os.path.join(templates_dir, "templates.json"), "w") as f:
    json.dump(catalog, f, indent=2)
    f.write("\n")
PY
echo "packaged: $OUT"
find "$OUT" -maxdepth 2 -type f | sort
