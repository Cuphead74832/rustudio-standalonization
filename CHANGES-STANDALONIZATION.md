# Standalonization fork — modifications

This is a modified version of rustudio (GPL-3.0-only; see LICENSE and
CREDITS.md for original authorship/attribution), based on commit 560adf00.
Modifications in this fork, for personal game preservation:

- Removed Publish/Save to Roblox entry points and official Team Create UI.
  Roblox account login/token remains for official asset delivery.
- Asset Server setting (alternative asset-delivery prefix, id appended).
- Offline Projects: multi-place `<PlaceId>.rbxl` folders, `assets/`
  priority + HTTP-200-only auto-cache, Project Tree (replacing Rojo UI),
  main-scene selection, auto-reload on creation.
- Godot-style standalone export: profiles, one-time disclaimer, every
  place embedded in the exe with scripts bytecode-compiled and payload
  obfuscated by default (profile checkboxes disable), contents +
  `contents/gameasseting` offline assets, single-file option,
  Linux/Windows Client+Server templates in `templates/`.
- Standalone runtime: joinscript menu (Play / Play Offline / Connect /
  Config), headless Server template, TeleportService between place files
  (multi-instance replication default), local DataStore savefile beside
  the exe (never bundled, created lazily on first write, read-only
  tolerant), `IsStudio()` false, no internet fetching.
- Local Team Create: host/join a session from the home page over TCP
  (whole-place sync).

Windows build fix (2026-12-25): Windows exes must be linked with
clang + ld.lld and a static mingw runtime
(`tools/standalone/build-windows.sh`). Linking with the default mingw
gcc/GNU ld (binutils 2.41) produced exes that crashed with 0xC0000005 in
`std::rt::lang_start_internal` (native TLS) before main. The shipped
Windows studio/templates import no libstdc++/libgcc/libwinpthread DLLs.

Standalones are for personal use/preservation and sharing with friends;
they include the contents folder and must not be publicly distributed or
monetized. See the in-app export disclaimer.

Fix round (2026-12-26, Cuppy's Windows test report):
- Asset crawling force-unloads and re-requests every referenced asset on
  offline-project creation, missing assets on project load, and all
  assets before export (bypassing memory/disk/project caches); only
  successful responses are cached into the project. Script numeric ids
  (require/LoadAsset) and a StarterCharacter/HumanoidDescription pass
  are included in enumeration. Project Tree has a Re-crawl button.
- Standalone menu: no loading bar, no year, no creator checkmark.
- Export Profiles window reformatted (bounded size, stacked options).
- Ctrl+C copy works during playtest when Explorer/a Studio tool/the
  Server view owns the keyboard; paste after Stop works.
- Export profiles live in the offline project (export-profiles.json),
  not the studio config. Standalones only export from an offline
  project.
- Single-file exports write literally one file; contents ship as the
  whole Studio root (content/ + ExtraContent/ + PlatformContent/) and
  the runtime resolves them from the bundle with no internet fetch.
- Profile icon is embedded as the Windows exe icon resource and used
  as menu/window icon on every platform.
