#!/usr/bin/env bash
# Assemble a studio package (any host platform) with every standalone
# template that was built. Used by .github/workflows/studio-build.yml;
# package-windows.sh remains the local Linux->Windows route.
#
# Usage: package-studio.sh <windows|linux|mac> <out-dir> <studio-path>
#   studio-path: rustudio.exe (windows), rustudio (linux), or a
#   rustudio.app bundle directory (mac).
# Templates are read from dist/templates/ (override: EXTRA_TEMPLATES):
#   windows-client.exe windows-server.exe linux-client linux-server
#   mac-client web-client/ android-client.apk
# Absent templates are catalogued built:false in templates.json.
set -euo pipefail
cd "$(dirname "$0")/../.."
PLATFORM="${1:?platform: windows|linux|mac}"
OUT="${2:?output directory}"
STUDIO="${3:?studio binary or .app path}"
EXTRA_TEMPLATES="${EXTRA_TEMPLATES:-dist/templates}"

rm -rf "$OUT"
mkdir -p "$OUT/templates"
if [ -d "$STUDIO" ]; then
  cp -R "$STUDIO" "$OUT/$(basename "$STUDIO")"
else
  cp "$STUDIO" "$OUT/$(basename "$STUDIO")"
  chmod +x "$OUT/$(basename "$STUDIO")" 2>/dev/null || true
fi
for name in windows-client.exe windows-server.exe linux-client \
            linux-server mac-client android-client.apk; do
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
cp api-dump.json LICENSE README.md CREDITS.md \
   CHANGES-STANDALONIZATION.md STANDALONIZATION-PROGRESS.md "$OUT/"
[ -d plugins ] && cp -r plugins "$OUT/plugins"
if [ "$PLATFORM" = windows ]; then
  cp tools/windows/install.ps1 tools/windows/install.cmd \
     tools/windows/uninstall.cmd "$OUT/" 2>/dev/null || true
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
echo "packaged ($PLATFORM): $OUT"
find "$OUT" -maxdepth 2 | sort
