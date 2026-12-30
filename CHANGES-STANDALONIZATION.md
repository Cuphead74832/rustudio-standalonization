# Standalonization fork - modifications

This is a modified version of rustudio (GPL-3.0-only; see LICENSE and
CREDITS.md for original authorship/attribution), based on upstream 0.11.5 (a00f0eb8), manually re-applied over the
standalonization fork; upstream Actions/workflow changes were skipped.
Modifications in this fork, for personal game preservation:

- Removed Publish/Save to Roblox entry points and official Team Create UI.
  Roblox account login/token remains for official asset delivery.
- Asset Server setting (alternative asset-delivery prefix, id appended).
- Offline Projects: multi-place `<PlaceId>.rbxl` folders, `assets/`
  priority + HTTP-200-only auto-cache, Project Tree (replacing Rojo UI),
  main-scene selection, auto-reload on creation.
- Terrain material texture packs are implicit engine assets: the
  crawl/export bundles the packs for the terrain materials present
  (and the maps inside them), so offline standalones draw textured
  terrain instead of white.
- Godot-style standalone export: profiles, one-time disclaimer, every
  place embedded in the exe with scripts bytecode-compiled and payload
  always obfuscated (no opt-out), contents +
  `contents/gameasseting` offline assets, single-file option,
  Linux/Windows Client+Server templates in `templates/`.
- Standalone runtime: joinscript menu (Play / Play Offline / Connect /
  Config), headless Server template, TeleportService between place files
  (multi-instance replication default), local DataStore savefile beside
  the exe (never bundled, created lazily on first write, read-only
  tolerant), `IsStudio()` false, no internet fetching.
- Local Team Create: host/join a session from the home page over TCP
  (whole-place sync).
- Mac export target (Client-only, always single-file): `.app` bundle
  (universal template, payload overlay, ad-hoc signing after append).
  Android standalone support is currently scrapped due to lack of
  resources and heavy requirements, and it is commented out, with no
  plans to make an Android standalone due to this; however, the studio
  part can still be attempted to compile.
  Template build script in `bash tools/standalone/build-mac.sh` /
  `bash tools/standalone/build-android.sh`, CI in
  `.github/workflows/standalone-templates.yml`;
  `templates/templates.json` catalogs templates a package did not
  build, with the reason.

Windows build fix (2026-12-25): Windows exes must be linked with
clang + ld.lld and a static mingw runtime
(`bash tools/standalone/build-windows.sh`). Linking with the default mingw
gcc/GNU ld (binutils 2.41) produced exes that crashed with 0xC0000005 in
`std::rt::lang_start_internal` (native TLS) before main. The shipped
Windows studio/templates import no libstdc++/libgcc/libwinpthread DLLs.

Standalones are for personal use/preservation and sharing with friends;
they include the contents folder and must not be publicly distributed or
monetized. See the in-app export disclaimer.

Fix round (2026-12-26, the Windows test report):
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

Edit round 2 (2026-12-26, the test report):
- Memory-only standalones: no .standalone-cache and no exposed rbxl on
  disk for single-file or folder exports. Places parse from memory;
  single-file contents/assets serve from an in-memory VFS. Folder
  exports keep contents/gameasseting on disk as before. Stale caches
  from older builds are removed at startup.
- Export crawl is incremental: asset ids already in the offline
  project's assets/ are skipped (not re-requested); project creation
  and the Re-crawl button still force every asset. Failures are never
  cached.
- Standalones never look up real Roblox user info: name/id/avatar/
  thumbnail/userinfo requests answer from the established identity or
  fail offline; no network identity lookup.
- Leave returns to the main menu (host and client), with BindToClose
  run gracefully; server quit likewise.
- Windows Server exports get a real console (PE subsystem patched to
  CUI at export, runtime console attach fallback); client stays GUI.
- Client standalone can join a Server standalone (host instance routing
  fixed); join key mismatches are logged/explained. Default port
  53640 UDP.
- Payload key is unique per studio start (fresh OS-random key each
  session, CLI per invocation), patched into the exported exe as two
  masked shares; the old constant key is gone and old constant-key
  payload frames are rejected (re-export). Key material still ships in
  the exe, so this is harder obfuscation, not impossibility.
- Edit round 3: round-2 mouse/cursor changes reverted (previous mouse
  behavior restored); anticheat motion-validation kicks removed (bad
  packets dropped, peers never disconnected for motion); studio window
  refocus rescans the Offline Project folder; embed/bytecode/obfuscate
  are mandatory with no opt-out checkboxes (old profiles migrated,
  legacy plain payload frames still load); server TeleportService
  thread-overflow fixed (64 MiB stack server thread + PE stack reserve,
  no double place parse); client teleport fully unloads previous place
  (terrain/grass/sky/GUI/sounds); chat microphone button never created
  (no voice backend: eligibility and default voice always off).
- Edit round 4: Export Profiles Duplicate button (deep copy, unique
  "X copy"/numbered name, copy becomes selected, persisted to the
  project export-profiles.json); client teleport lockup fixed (the
  destination instance's peer errored on the guest's in-flight input
  packets from the previous place and was dropped, freezing the
  client on the loading screen - pre-join non-Hello packets are now
  dropped, stale queued packets drained on teleport rejoin, guest
  snapshot drain is time-budgeted during chunked joins with smaller
  join chunks, the old place's viewport is not rendered under the
  loading overlay, and standalone repaints are paced); standalone
  purchase prompts say "This purchase is emulated, you will not be
  charged. Enjoy :)" (regular, bulk, and subscription prompts;
  Studio text unchanged).
- Edit round 5: client teleport freeze root-caused deeper - the QUIC
  link's recv polled both reliable and unreliable queues and dropped
  the second message whenever both were ready, losing teleport
  notices/snapshot chunks on real connections (invisible to the
  local-link test); recv now drops nothing (regression test). Guest
  teleport phase logging added; loading no longer clears before the
  destination join completes. Loading screens show the same
  tilted-squares logo as the main menu, and TeleportService holds at
  least 300 ms on the "Teleporting" screen (parked requests, minimum
  display gate) so it is always seen. Empty profile UserId now
  generates a persistent OS-random 10-digit UserId on standalone
  startup (config/IndexedDB), unless Config or the profile sets one.
  Mac (single-file .app, Client only), Web (single-file .html only,
  Play Offline only with Connect greyed, no Server; removed in
  round 8) and Android (signed APK, no Server, per-computer signing key
  generated on first studio start with automatic renewal checks)
  export platforms added with build scripts and a CI template
  workflow; templates not built for a package are catalogued absent
  in templates.json with the export UI explaining how to build them.
- Edit round 6: Export Profiles Options are pinned visible below the
  scrolling fields (window sized/clamped to screen), including the
  new "Debug logs" checkbox (off by default; only then does a
  standalone write standalone.log - phase lines still go to stderr).
  Web template key slot fixed: the standalone crate was
  dead-code-eliminated from the wasm because nothing reachable
  referenced it; the web entry now anchors the slot, the slot
  carries a sentinel tail, the exporter patches only
  sentinel-validated wasm slots, and the Web template build script
  verified the shipped bytes. Android exporter no
  longer tries to patch slotless helper libs. Client teleport is
  now disconnect/reconnect (client only; host teleport unchanged):
  the guest disconnects (full unload guaranteed), shows the
  Teleporting screen, and reconnects declaring the destination
  place in its hello handshake; the host routes the fresh join to
  that instance, creating it if needed, with teleport arrival data
  carried across. Failure returns to the menu with a message.

- Edit round 7 (superseded by round 8): Web standalone boot wiring.
  An exported .html then
  boots the standalone player shell instead of the studio: the web
  entry detects the embedded payload and runs the menu (Play and
  Connect greyed out, Play Offline and Config working, same logo /
  game name / creator / icon as native), offline Play with assets
  only from the payload's bundled contents/gameasseting in memory,
  IsStudio false, no studio panels, offline teleport between payload
  places with the Teleporting loading screen, and DataStore
  savefiles + Config (including the generated 10-digit UserId)
  persisted in IndexedDB under the same savefile names as on disk,
  lazily created on first write. A payload that fails to decode
  shows a standalone error screen and never falls back to the
  studio; the plain web editor page (no payload) booted as before.

- Edit round 8: permission-denied fix + Web standalone removed.
  Every workflow invocation of a shell script in
  `.github/workflows/studio-build.yml` and
  `.github/workflows/standalone-templates.yml` now runs through
  `bash` explicitly (including `bash tools/macos/bundle.sh` and
  `bash tools/standalone/package-studio.sh`), so a checkout that
  loses the executable bit no longer fails with "Permission
  denied"; the scripts keep their executable bit, and standalone
  script commands in docs/messages use the `bash` prefix too.
  The Web standalone export target is removed completely, not
  left dormant: no Web platform in the export profiles or CLI
  (`--platform web` is a clear error), no `web-client` template,
  no `tools/standalone/build-web.sh`, no single-file `.html`
  assembly, no IndexedDB standalone storage, and the manifest
  hosting flags (`play_offline_only` / `connect_greyed`) are gone
  (old manifests carrying them still load; serde ignores the
  unknown fields). A saved profile whose platform is "Web" loads
  as Windows instead of failing, in both the export profile JSON
  and the Export Profiles window draft (migrated on save), so it
  can be re-pointed at a remaining platform. The upstream web
  studio (browser editor) is untouched and boots exactly as
  before. Client teleport disconnect/reconnect, host teleport,
  Options/Debug logs, Mac/Android targets and the generated
  UserId are unchanged.
  Deleted files: `tools/standalone/build-web.sh`,
  `crates/rustudio-web/src/standalone_app.rs`,
  `crates/rustudio-web/src/standalone_storage.rs`,
  `crates/rustudio-standalone/src/storage.rs` (the key/value
  storage trait only the Web shell used). The Web template jobs
  were also removed from both workflows above.

- Edit round 9: Android standalone parity + dispatch-only workflows
  + Android Integer compile fix.
  The Actions Android template build failed at
  `crates/rustudio-player/src/play.rs` with
  `Value::Integer(seq as i64)` where mlua `Integer` is i32 on
  Android; it now goes through `rustudio_engine::lua_int`
  (Integer when it fits, Number fallback, exact comparison kept).
  Every `Value::Integer(...)` cast/variable construction was
  audited; that was the only non-portable one.
  Android exported APKs now boot the standalone player shell from
  the payload asset instead of the studio: same menu (Play / Play
  Offline / Connect / Config per profile, Client only, no
  Server), tilted-logo loading screens with the 300 ms Teleporting
  hold, identity with generated persistent 10-digit UserId,
  IsStudio false, no studio panels, no asset crawling or network
  fetch, TeleportService parity including the client
  disconnect/reconnect hello declaring the destination PlaceId
  (host unchanged), emulated purchase text, mic/anticheat/
  identity-lookup rules and Debug logs off by default - all by
  running the same native standalone runtime as Windows/Linux/Mac.
  DataStore savefile, standalone config and the opt-in debug log
  live in app-private storage, never the read-only native-lib dir.
  A payload asset that is present but corrupt or missing a listed
  entry shows an error and never falls back to the studio; only
  an APK with no payload asset (studio / bare template) boots the
  studio.
  Assets and contents are copied into the APK at export time
  only: the exporter injects `assets/standalone-payload.bin`,
  copies contents under `assets/contents/` and game assets under
  `assets/contents/gameasseting/`, lists them in the payload
  manifest, and strips any such entries already in the template.
  The template APK carries no payload/contents/gameasseting (the
  build script and both template workflows now fail if it does,
  and studio plugins are no longer copied into the template);
  the runtime reads the listed entries through the APK asset
  manager and serves them from memory. Signing, key-slot patching
  in every ABI lib, manifest identity and icon replacement are
  unchanged.
  No workflow starts on push anymore: upstream `ci.yml` and
  `web-check.yml` are `workflow_dispatch` only like the other
  four; a manual branch dispatch of ci.yml runs checks + artifact
  builds, a manual `v*` tag dispatch runs only the release job.
  Studio telemetry auto-upload is not initialized for exported
  games, and the manifest documents-provider authority is
  rewritten per game so multiple exported APKs (and the studio)
  can install side by side.

- Edit round 10: Mac template job removed from GitHub workflows.
  `template-mac` (studio-build.yml) and `mac-template`
  (standalone-templates.yml) are deleted, with their needs and
  artifact download references: macOS runners are scarce, and a
  queued/timed-out Mac template job must never abort the Android
  or studio jobs again. This is workflows only - the local
  `bash tools/standalone/build-mac.sh`, the Mac export platform
  and .app assembly are unchanged. Packages catalogue mac-client
  as not built with a reason pointing at the local script, and
  package scripts never require it. The mac studio platform
  choice in studio-build.yml remains and still needs a macOS
  runner when selected.

- Upstream 0.11.5 manually applied: Audio API and local voice chat
  (microphone kept, whole engine, studio and standalones, both peers;
  speech is never sent to Roblox services), Luau Analysis, device-play
  LAN pairing, UGC/avatar import, mobile Browser panel, web offline
  studio support, MCP updates, engine honours and physics/render fixes.
  Roblox cloud publish/save/upload and Team Create cloud stay removed.
  Window/taskbar frame fixes apply to the studio only, not standalones.
- Auto-updater removed completely: official rustudio updates are never
  checked, downloaded or installed by this fork.

- Standalone voice fix: exported games skip the microphone consent
  popup entirely (permission is allowed there, the microphone button is
  the choice, and no consent is persisted), the microphone indicator is
  shown over the standalone game, one place instance stopping no longer
  ends the microphone for the other instances in the process, and two
  clients in one process no longer steal the microphone from each other
  every frame. Debug logs name why voice turned on or off. Exported
  standalones write nothing to the rustudio appdata: settings and game
  settings are memory-only and disk caches (pipeline, bytecode, app
  storage, collision) are off there.
- Export wizard "Sleep Places" checkbox, on by default, Server
  profiles only (greyed out on Client): on keeps place instances
  lazy (start on first join, unload when empty); off starts every
  bundled place instance at server startup and never unloads an
  empty one. Old profiles and manifests default to on.
