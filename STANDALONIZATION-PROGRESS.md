# Standalonization progress

Base: 560adf00 (main). Fork: Cuphead74832/rustudio-standalonization.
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
- Screenshots skipped per Cuppy (no GPU adapter in cloud; headless screenshot failed, no-render produced JSON only). UI not visually verified; Cuppy tests on Windows.
- Remaining: final Windows studio relink (DLL-copy export change), rustudio-standalone tests re-run, package zip + source zip + SHA256.

## Final 2026-12-25 ~21:00 CET
- Windows studio relink exit 0 (11m38s). Export re-verified after /tmp wipe: server single-file + client folder, payload plaintext checks clean (asset + bytecode marker not present unobfuscated), server BYTECODE_OK 111 999, no savefile.
- Package: dist/rustudio-standalonization-windows (studio stripped 132M, windows templates 97M ea, linux templates 88M ea, DLLs root+templates, templates.json).
- Zips in ~/workspace/your_files/: windows 218M sha256 0025ad4108e21833ebd9c234abf1cb3c45d6917defc9ae270e2c1f4b5e5d6e8c; source 41M (no target/.git/dist, PATCH-SUMMARY.txt, base 560adf00) sha256 882a484f01612973bc6542456af913f96d6d9577a938be8601a8622238c89fc0.
- Not committed/pushed; tree left uncommitted for Cuppy.

## Windows crash fix (2026-12-25 evening)
- First Windows package crashed on Cuppy's PC: exit -1073741819 (0xC0000005),
  empty stdout/stderr. Reproduced under Wine: page fault in
  std::rt::lang_start_internal first native-TLS access, before main.
- Cause: GNU ld (binutils 2.41) + Rust std native TLS. Minimal Rust hello
  crashes identically with default mingw linker; clang+ld.lld link runs.
  Not DLL variant/strip/wgpu/stack/CPU.
- Fix: tools/standalone/build-windows.sh (clang/lld, static libgcc,
  static win32 libstdc++ via search-dir trick). Exes import no mingw DLLs.
- Player verified under Wine: --help exit 0, usage printed.
