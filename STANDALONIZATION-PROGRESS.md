# Standalonization progress

Base: 560adf00 (main). Fork: the standalonization fork.
Plan: ~/memory/topics/rustudio.md. Login/token for official asset delivery MUST stay.

## Slices
0. Cross-compile spike (mingw windows-gnu player+studio) — pending mingw install; baseline cargo check -p rustudio-player running.
1. Payload core (rustudio-standalone crate) — in progress.
2. Export system + profiles + disclaimer — in progress.
3. Offline Projects / Project Tree / main scene / Asset Server — in progress.
4. Publish/Save removal (login/token kept), Rojo removal — in progress.
5. Standalone runtime menu/Play/Offline/Connect/Config — in progress.
6. TeleportService solo + multi-instance (mode 3 default) — in progress.
7. Local Team Create host/join — in progress.
8. Packaging Windows build + templates + source — pending.
9. Verification with place.rbxl, screenshots, hashes — pending.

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
- Fix: tools/standalone/build-windows.sh (clang/lld, static libgcc,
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
