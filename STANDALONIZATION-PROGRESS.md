# Standalonization progress

Base: 560adf00 (main). Fork: the standalonization fork.
Plan: ~/memory/topics/rustudio.md. Login/token for official asset delivery MUST stay.

## Slices
0. Cross-compile spike (mingw windows-gnu player+studio) - pending mingw install; baseline cargo check -p rustudio-player running.
1. Payload core (rustudio-standalone crate) - in progress.
2. Export system + profiles + disclaimer - in progress.
3. Offline Projects / Project Tree / main scene / Asset Server - in progress.
4. Publish/Save removal (login/token kept), Rojo removal - in progress.
5. Standalone runtime menu/Play/Offline/Connect/Config - in progress.
6. TeleportService solo + multi-instance (mode 3 default) - in progress.
7. Local Team Create host/join - in progress.
8. Packaging Windows build + templates + source - pending.
9. Verification with place.rbxl, screenshots, hashes - pending.

## Deviations / gaps
(to fill)

## Build evidence so far
- cargo test -p rustudio-standalone: 9 passed.
- cargo check -p rustudio (Linux studio+player+engine+core): exit 0.
- cargo check -p rustudio-player --target x86_64-pc-windows-gnu (mingw): exit 0.
- Linux release build: running. Windows release build: queued after.

## Update 2026-12-25 ~20:52 CET
- Windows release build exit 0 (studio 180M, player 134M, exporter 12M); Linux studio 160M/player 113M.
- Export end-to-end proven on Linux: offline project with places 111 (place.rbxl) + 222 (place-2d4ea38b.rbxl) + asset; server single-file and client folder exports both pack 2 places/1 asset; folder mode writes contents/gameasseting/.
- Exported Linux server runs headless, prints Place 111/GameId 999, executes stdin Luau, quits cleanly, creates NO DataStore savefile (lazy creation verified).
- Bytecode bug found+fixed: BinaryString Source corrupted by reflection-DB reader (Health script malformed bytecode); bytecode now marker+base64 in Source, engine decodes; re-exported server runs with zero malformed errors, BYTECODE_OK printed.
- mingw runtime DLLs (libstdc++-6, libgcc_s_seh-1, libwinpthread-1) bundled in package root+templates; export copies template-side DLLs beside exported game.
- Screenshots skipped per request (no GPU adapter in cloud; headless screenshot failed, no-render produced JSON only). UI not visually verified; Windows testing.
- Remaining: final Windows studio relink (DLL-copy export change), rustudio-standalone tests re-run, package zip + source zip + SHA256.

## Final 2026-12-25 ~21:00 CET
- Windows studio relink exit 0 (11m38s). Export re-verified after /tmp wipe: server single-file + client folder, payload plaintext checks clean (asset + bytecode marker not present unobfuscated), server BYTECODE_OK 111 999, no savefile.
- Package: dist/rustudio-standalonization-windows (studio stripped 132M, windows templates 97M ea, linux templates 88M ea, DLLs root+templates, templates.json).
- Zips in ~/workspace/your_files/: windows 218M sha256 0025ad4108e21833ebd9c234abf1cb3c45d6917defc9ae270e2c1f4b5e5d6e8c; source 41M (no target/.git/dist, PATCH-SUMMARY.txt, base 560adf00) sha256 882a484f01612973bc6542456af913f96d6d9577a938be8601a8622238c89fc0.
- Not committed/pushed; tree left uncommitted for the maintainer.

## Windows crash fix (2026-12-25 evening)
- First Windows package crashed on the test PC: exit -1073741819 (0xC0000005),
  empty stdout/stderr. Reproduced under Wine: page fault in
  std::rt::lang_start_internal first native-TLS access, before main.
- Cause: GNU ld (binutils 2.41) + Rust std native TLS. Minimal Rust hello
  crashes identically with default mingw linker; clang+ld.lld link runs.
  Not DLL variant/strip/wgpu/stack/CPU.
- Fix: bash tools/standalone/build-windows.sh (clang/lld, static libgcc,
  static win32 libstdc++ via search-dir trick). Exes import no mingw DLLs.
- Player verified under Wine: --help exit 0, usage printed.

## Fix round 2026-12-26 (test report 01:06-01:08)
Items: force recrawl on project create/load-missing/export + script ids
+ StarterCharacter pass; menu bar/year/checkmark removed; Export
Profiles window reformatted; copy during playtest; profiles moved into
offline project; export gated to offline projects; single-file fixes
(contents root, runtime env, one file only, stale extraction); icon
embedded in Windows exe (editpe) + menu/window icon.
Verification 2026-12-26: core recrawl counting-server test + script/
StarterCharacter enumeration test pass; rustudio-standalone 9 tests
pass; Linux release studio+player build; Windows clang/lld build
38m10s, no mingw DLL imports; Wine player --help exit 0; Linux
single-file server export = exactly one file, runs headless, clean
quit, no DataStore savefile, contents root layout extracted; Windows
single-file server export = one exe, RT_ICON x6 + RT_GROUP_ICON
resource present, extracted payload under Wine. Clipboard playtest
test compile was stopped after ~30min (not run); fix is code-reviewed
+ studio compiles. Export Profiles window not screenshot-verified
(no GPU). Not client-verified.

## Edit round 2 (2026-12-26)
A memory-only (VFS contents/assets, no cache/rbxl disk), B export crawl
skip existing, C standalone identity lookup blocked, D leave->menu
graceful, E Windows server console (subsystem patch + AllocConsole
fallback), F client->server join fixed (rendered-instance routing),
G per-studio-start payload key (masked shares in exe slot, old frames
rejected), H OS cursor hidden on icon change. Evidence: counting-server
export-skip test, standalone name-lookup unit test, payload key tests
(9), subsystem tests (2), Linux single-file/folder no-cache E2E, Linux
client->server join+guest leave+host leave+server quit E2E (UDP shim
for VM seccomp, not shipped). Cursor/menu visuals not verified (no GPU).

## Edit round 3 (2026-12-26)
1 mouse H reverted to previous behavior; 2 anticheat motion kicks
removed (drop packet, never disconnect); 3 refocus rescans offline
project; 4 embed/bytecode/obfuscate mandatory, opt-outs removed,
legacy plain frames still load; 5 server teleport thread-overflow
fixed (64MiB server thread, PE stack reserve, place_exists no parse);
6 teleport full unload (terrain/grass/sky/GUI/sounds); 7 mic button
never created (voice eligibility/default off).
Evidence round 3: standalone 13 tests pass; mic gate test pass;
teleport regression test pass; Linux server single-file export runs,
no files created; Windows clang/lld build green, SizeOfStackReserve
0x4000000; exported Windows server subsystem CUI, Wine console output
to UDP bind (Wine UDP unsupported), no cache files. Maintainer-name
grep over source tree: zero hits.

## Edit round 4 (2026-12-26)
1 Export Profiles Duplicate button (deep copy, unique copy/numbered
name, selected, persisted); 2 client teleport lockup root-caused:
destination peer (joined=false) errored "invalid client packet" on
the guest's continuous in-flight input from the previous place and
was dropped, leaving the client on the loading screen rendering the
old viewport at unpaced repaint (fans). Fixes: pre-join non-Hello
packets dropped not errored, stale queue drained on teleport rejoin
(fresh-join Hello never drained), guest recv budget applies during
chunked join, join chunks 1024 instances/1 MiB, viewport skipped
under loading overlay, standalone repaint paced ~120fps/menu 60fps,
teleport diagnostics line. 3 standalone purchase text exact
emulated string in regular/bulk/subscription prompts, Studio
unchanged; error "has not been charged" lines left (true both modes).
Evidence: new guest teleport there-and-back regression test passes
(0.88s, previous marker gone each leg); duplicate-name unit tests
pass; standalone crate tests pass. Real UDP client->server teleport
not reproducible in this VM (UDP seccomp-blocked); in-process local
link only, not client-verified.

## Slice B: Mac/Web/Android export plumbing (2026-12-26)
Platforms Mac/Web/Android added (serde-additive; old profiles load).
Rules enforced in export + UI: Mac Client-only single-file .app, Web
Client-only one .html (no folder toggle, manifest hosting flags;
removed in round 8), Android Client-only signed .apk
(all ABIs). Mac: universal Mach-O template -> .app bundle, payload
overlay append (all key slots patched, one per slice), Info.plist,
icon.icns from profile icon, ad-hoc codesign/rcodesign AFTER append
with payload re-read verification (unsigned + warning when no
signer). Web: wasm+glue+payload frame embedded base64 in one .html,
key slot patched in wasm, frame handed to runtime via JS globals;
IndexedDB DataStore/config storage bridge in rustudio-web
(preload cache + async flush; engine wiring is player-runtime side).
Android: template APK payload-asset injection, key slot patched in
every ABI .so, binary-manifest package/label rewrite, icon replace,
old signature stripped, zipalign-on-write, apksigner with
per-computer key (generated first studio start via keytool, 30y
validity, auto-renew inside last year; renewed key = new signing
identity, installed apps must reinstall; NO shared/default key,
export fails clearly without keytool/apksigner).
Templates: templates.json catalogs mac/web/android as built or
not-built with reason; package script includes them from
dist/templates/ when present; missing-template export error names
the build script. Build scripts for Mac/Web/Android + CI workflow
standalone-templates.yml (macos-latest / ubuntu web / ubuntu
android jobs).
Template build state in this VM: mac-client NOT BUILT (no Darwin SDK;
cross-build needs user-supplied SDKROOT, Apple SDKs are not
downloaded from unofficial sources - CI macos job builds it);
Web template: see wasm attempt note below; android-client.apk NOT
BUILT (no JDK/NDK/Android SDK in VM - CI android job builds it).
Web toolchain attempt in VM: wasm32 target added, wasi-sdk 34.0 +
wasm-bindgen-cli 0.2.130 (prebuilt) installed; cargo check and cargo
build -p rustudio-web --target wasm32-unknown-unknown both pass
(dev profile build 23m40s; release template build not run in VM).
wasm-bindgen glue generated from the built module:
player.js + player_bg.wasm, no snippets/relative imports, so the
single-file .html Blob-import boot works structurally. Exported
.html not browser-run; web standalone boot wiring (payload ->
player) is player-runtime side, storage/payload accessor provided
in the web shell. Android template NOT BUILT in
VM (no JDK/NDK/SDK; not downloaded), Mac template NOT BUILT (no
Darwin SDK); both have CI jobs. Standalone crate: 27 tests pass.

## Edit round 5 (2026-12-26/27)
1 client teleport freeze: QUIC Link::recv dropped co-queued second
message (reliable teleport/snapshot chunks lost on real connections);
recv drops nothing now, regression test; guest phase logging to
stderr + standalone.log; join chunk budget always on QUIC, max 4
chunks/frame; loading clears only after destination joined + gate.
2 loading screens: shared tilted-squares logo (menu = loading),
TeleportService minimum 300ms + 2 frames "Teleporting" all modes
(parked requests/min-display, no frame sleep).
3 generated UserId: empty profile default -> OS-random 10-digit,
persisted config, profile/Config override.
4 Mac .app single-file Client-only export plumbing + build-mac.sh +
CI; template not built in VM (no Darwin SDK; unofficial SDKs refused).
5 Web single .html only, Play Offline only, Play+Connect greyed;
wasm dev build proven, release template
build attempted in VM; browser boot not verified.
6 Android signed APK Client-only export plumbing, per-computer
signing key generated first studio start, renewal check every start
(30y validity, renew last year), build-android.sh all ABIs + CI;
template not built in VM (no JDK/NDK/SDK).
Evidence: standalone 27 tests, recv regression, guest teleport
there-and-back, UserId tests, Linux release, Windows clang/lld
release no mingw DLL imports. Maintainer-name grep zero.
Not client-verified.

## Edit round 6 (2026-12-27)
1 Export Profiles Options pinned visible (fields scroll, Options +
footer pinned, window clamped to screen); Debug logs checkbox added,
off by default, gates standalone.log creation/writes (stderr kept).
2 Web key slot: standalone crate was dead-code-eliminated from wasm
(no reachable reference); web entry anchors slot, sentinel tail,
sentinel-validated wasm patcher, template script verifies shipped
bytes; Android helper libs without slots skipped. Web template
rebuild required (Actions). Verified here: dev wasm rebuilt with
marker+sentinel present, glue kept anchor, test project Web export
produced one .html with patched nonzero key shares.
3 Client teleport disconnect/reconnect (client only, host
unchanged): hello v2 declares target place + arrival data; host
pending joins route to that instance (created if needed, kept
alive for reconnect); guest disconnects, Teleporting screen,
reconnects as fresh join; failure -> menu + message. Tests:
hello target, debug-log gate, guest teleport there-and-back,
standalone crate 31 tests. Real UDP/Windows still maintainer test.
Source-only delivery; maintainer recompiles via Actions.

## Edit round 7 (2026-12-27)
Web export booted the studio: payload accessor existed but nothing
called it. Now web entry detects payload globals and boots the
standalone shell: menu
with Play/Connect greyed, Play Offline + Config, logo/name/creator/
icon, loading screens, offline teleport between payload places,
assets only from bundled contents/gameasseting in memory,
IsStudio false. Identity/places registered in rustudio-player
standalone (wasm), offline teleport enabled on wasm. Engine gained
DataStore key/value storage callbacks; web wires IndexedDB
(savefile names as keys, lazy first-write creation) + Config +
generated 10-digit UserId persistence. Payload decode error ->
standalone error screen, never studio; no payload -> studio as
before. Evidence: wasm + native checks green, standalone 31 tests,
release web template rebuilt (key slot verified), test project
re-exported one example .html. Headless Chrome in this VM refuses
startup (WebGL domain policy), so menu render is not screenshot-
verified here; maintainer browser test decides.

## Edit round 8 (2026-12-27)
1 Permission denied: every .sh invocation in studio-build.yml and
standalone-templates.yml now runs via bash explicitly (standalone
build/package scripts and tools/macos/bundle.sh); scripts keep +x;
docs/messages use the bash prefix for standalone scripts.
2 Web standalone removed completely (not dormant): platform, CLI,
template, .html assembly, manifest hosting flags, IndexedDB shell,
workflow template jobs, package catalog entries. Deleted files:
`tools/standalone/build-web`.sh,
crates/rustudio-web/src/standalone_app.rs,
crates/rustudio-web/src/standalone_storage.rs,
crates/rustudio-standalone/src/storage.rs. rustudio-web restored to
upstream studio boot; engine/player Web-standalone wiring removed
(wasm standalone surface is inert stubs for web studio play). Old
"Web" profiles load as Windows (core profile + UI draft, migrated
on save); old manifests with the hosting flags still deserialize.
Kept: client teleport disconnect/reconnect, host unchanged,
Options/Debug logs, Mac/Android, generated UserId.

## Slice A: Android Integer portability + dispatch-only workflows (2026-12-27)
1. `crates/rustudio-player/src/play.rs:10298`: `Value::Integer(seq as i64)`
   (compile error where mlua `Integer` is i32, e.g. 32-bit Android) replaced
   with `rustudio_engine::lua_int(seq as i64)` - Integer when it fits in
   `mlua::Integer`, Number (f64) fallback, so the Luau sequence comparison
   stays exact instead of truncating. Same helper already used in this file.
   Audit of every `Value::Integer(...)` construction with a cast/variable
   across `crates/` + `src/` (325 total occurrences incl. patterns): the
   play.rs site was the only genuinely non-portable one. Already portable,
   left untouched: `as mlua::Integer` casts (engine services.rs col_defer id,
   runtime_ext.rs CollisionGroupId, sharedtable.rs key, addons/host.rs
   selected), `as _` inferred casts (plugin_host/api_script_editor.rs x7),
   variable already `mlua::Integer` via try_from (addons/host.rs json_to_lua),
   inferred range variable (web_social_studio.rs test), literal/if-literal
   constructions, and `lua_int`'s own try_from+map in engine lib.rs. No
   `Value::Integer(... as i64/u64/usize/isize/u32/i32)` remains.
   Not recompiled in this shell (cargo not on PATH); change mirrors existing
   lua_int call sites in the same file.
2. Workflows dispatch-only: ci.yml and web-check.yml converted from
   push/pull_request (ci also v* tags) to `workflow_dispatch` only; no
   push/pull_request/tags/schedule triggers remain in any workflow. ci.yml
   push-gated jobs now gate on non-tag ref, so a manual branch dispatch runs
   checks + artifact builds and a manual v* tag dispatch runs only the
   release job (reusing artifacts from a successful manual main run for the
   same commit); concurrency groups no longer reference pull_request.
   All 6 workflows audited + YAML-validated (PyYAML): android.yml, ci.yml,
   ios.yml, standalone-templates.yml, studio-build.yml, web-check.yml each
   have exactly one trigger, workflow_dispatch. bash/sh script-invocation
   fixes preserved (ci.yml sh bundle/package + bash web package;
   studio-build/standalone-templates bash standalone scripts). Android
   standalone/exporter untouched.

## Edit round 9 (2026-12-27)
Android standalone parity: exported APK reads
assets/standalone-payload.bin via AssetManager, opens it with the
key slot in its own native lib (unpack_payload_frame_own_slot),
merges the manifest-listed assets/contents/ +
assets/contents/gameasseting/ entries (copied in at export time
only; template stripped/asserted clean in build script + both
template workflows, studio plugins no longer in template), and
runs the native standalone shell (detect_android with app-private
storage for DataStore/config/debug log; player_app Android entry;
studio run_android_standalone). Bare template/no payload boots
studio; corrupt payload errors, never studio. Exporter frame now
carries places/manifest/icon only for Android; contents/assets are
APK entries (game asset wins a gameasseting/ clash). Integer fix +
dispatch-only ci/web-check in Slice A above. Verification and
hashes recorded at packaging below.
Verification: cargo check rustudio-player + rustudio-standalone
and rustudio (studio) native green; cargo test
rustudio-standalone 28 passed (incl. APK injection with
contents/gameasseting entries, stale template entries stripped,
frame manifest lists); cargo test rustudio-player standalone
9 passed. Android target check attempted: rust targets installed,
but no NDK/JDK in VM (ring cc fails without Android clang/headers)
so Android-only code is API-reviewed against android-activity
0.6.1/ndk 0.9 sources, not compiled here; Actions is first compile.
All 6 workflows YAML-validated workflow_dispatch only.
Explorer follow-ups applied: studio telemetry not initialized
for exported games; documents-provider authority rewritten to
<bundle-id>.documents at export (install-conflict fix, tested).

## Edit round 10 (2026-12-27)
Mac template jobs removed from both workflows (template-mac /
mac-template, needs, artifact downloads): scarce macOS runners
timed out and aborted otherwise-successful runs (Android).
Local build-mac.sh + Mac .app export unchanged; packages
catalogue mac-client not-built with local-script reason;
package-studio simulated without mac-client OK. All 6 workflows
YAML-validated workflow_dispatch only, needs resolve. Mac studio
choice kept (still needs macOS runner when selected).
