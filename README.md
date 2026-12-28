<p align="center">
  <img src="assets/icons/rustudio-256.png" width="128" alt="rustudio icon">
</p>

<h1 align="center">rustudio - standalonization</h1>

<p align="center"><strong>Preserving your game outside the cloud, forever.</strong></p>

<p align="center">
  <a href="https://web.rustudio.org"><img src="https://img.shields.io/badge/Web-web.rustudio.org-26bdfd?logo=webassembly&logoColor=white" alt="Open Rustudio Web"></a>
  <a href="https://web.rustudio.org/mobile"><img src="https://img.shields.io/badge/Mobile-Android%20%26%20iOS-3DDC84?logo=android&logoColor=white" alt="Download Rustudio for Android and iOS"></a>
  <a href="https://discord.gg/pdVZpADpWr"><img src="https://img.shields.io/badge/Discord-join%20the%20server-5865F2?logo=discord&logoColor=white" alt="Join the rustudio Discord"></a>
  <a href="https://ko-fi.com/beebit"><img src="https://img.shields.io/badge/Ko--fi-support%20rustudio-FF5E5B?logo=ko-fi&logoColor=white" alt="Support rustudio on Ko-fi"></a>
</p>

This is a fork of [rustudio](https://github.com/rustudio-org/rustudio), the
open-source Roblox Studio replacement written in Rust, turned into a studio
that can **offlinate** a game: export it as a real, playable standalone that
runs **100% offline from minute 0**, with no cloud servers, no account, and
no internet fetch of any kind. Your places, your assets and the engine travel
together in one export you can keep on your own disk, on physical media, and
play years from now even if the cloud copy is gone.

A standalone is not a shortcut back to a cloud service. The exported game
loads its places from an embedded, protected payload and its assets from the
bundled `contents/gameasseting` folder. It cannot fetch anything from the
internet. If the cloud wipes the game, delists it, or shuts down tomorrow,
the standalone on your shelf still plays.

> **Official upstream repository:**
> [github.com/rustudio-org/rustudio](https://github.com/rustudio-org/rustudio)
> is the only official source and release page for rustudio itself. Official
> mobile builds (Android & iOS) are linked from
> [web.rustudio.org/mobile](https://web.rustudio.org/mobile), and the browser
> build runs at [web.rustudio.org](https://web.rustudio.org). This fork adds
> the offlination/standalonization features described below. Forks and
> redistributed builds must comply with the [GPL-3.0 license](LICENSE),
> preserve copyright attribution, and state any modifications.

![Editing a place in rustudio](docs/images/editor.png)

![Playing a test place in rustudio](docs/images/play-mode.png)

![The rustudio home screen](docs/images/home.png)

## A very human note

Hey this is my first time using AI for one of my projects and repositories, however before you can blame me the **original Rustudio is also AI** and so what better to edit an AI made job with another AI? Althrough theres still some hand-made code here and there, now i dont blame ANYONE for using AI after all even the big R is doing it themselfs and in order to re-create the roblox engine as is as 1:1 as possible, it would probably need the size of a company of employees and would still take years making your engine be out of date always if you dont use AI now AI is still a tool, so in this entire project i still participated and the AI was used as a tool to make part of the standalonization as well but this fork isnt 100% vibecode modified (*despite the original rustudio being 100% vibecoded*), when i saw Rustudio. I saw it, the only opportunity is here, in 2026 roblox announced standalones officially, however they lied, its really just a re-skin of the roblox engine and you still require the cloud servers to play, a **true standalone** comes with 100% offline play since minute 0 and doesnt depend from a cloud that can wipe your game or assets at any moment. Rustudio came out, despite being vibecoded  it is still 100% not-roblox code and the closest to an open source roblox engine recreation so far. It is not perfect but still, it is the closest replacement.

## Legal notice about standalones. No distribution is permitted.

Read this before exporting anything. Standalones exist for **personal game
preservation only**.

- **No public distribution and no monetization.** You may not publicly
  distribute a standalone, upload it to publishing or download sites, sell
  it, or otherwise monetize it.
- **Personal preservation, close friends, physical media.** A standalone is
  for preserving your own work or a game you love, for yourself and at most
  sharing privately with close friends or keeping it on physical media. That
  is the whole point of the feature, and the limit of it.
- **The `contents` folder is Roblox CDN material.** Exports include a
  `contents` folder (including `contents/gameasseting`) containing material
  that originates from Roblox's CDN - built-in Studio content and game
  assets. You cannot legally share that material publicly, and including it
  in an export does not give you any rights over it.
- **Obfuscation is not a DRM guarantee.** The embedded payload is obfuscated
  and scripts are compiled to bytecode with source stripped (see
  [Protection](#protection-always-on-no-opt-outs)), but the key necessarily
  ships inside the exported binary. This makes extraction and decompilation
  harder, not impossible, and it is not a promise that a standalone cannot
  be opened up.
- **GPL-3.0 applies to this code.** rustudio and this fork are licensed under
  the GNU General Public License v3.0 (`GPL-3.0-only`). Distributing a
  modified build of the studio or player requires the corresponding source,
  preserved copyright attribution, and a statement of your modifications.
  The license covers this code; it does not grant any rights over Roblox
  content, places, or assets you export with it.
- **Not affiliated with Roblox.** This project is independent. It is not
  made, endorsed, or supported by Roblox Corporation. "Roblox" and "Roblox
  Studio" are trademarks of Roblox Corporation.
- **No responsibility for misuse.** Neither the creator of Rustudio nor the
  owner of this standalonization fork is responsible for any misuse of these
  features. You are fully responsible for what you do with an export.
- **If your intention is public distribution or monetization, discontinue
  use.** Do not use this project for that. If you want to publicly
  distribute or monetize a game, do it only on the official platform.

The export wizard repeats this as a one-time disclaimer you must acknowledge
before your first export.

## How offlination works

The workflow is Godot-style: you keep an **Offline Project** on disk, and you
export standalones from it using prebuilt **player templates** for each
platform. Nothing about the export depends on a cloud service at play time.

### Offline Projects

- **Save as Offline Project** creates a Godot-like project folder containing
  your `.rbxl` place file(s) and an `assets` folder. Saving reloads the
  project automatically as an offline project, and the **Project Tree** tab
  shows its structure and switches between its place files. Refocusing the
  studio window rescans the folder, so place files or assets you drop in
  while the studio is open are picked up.
- **Multi-place projects:** places are named `<PlaceId>.rbxl` (for example,
  a place with PlaceId `1234` is `1234.rbxl`). The **main scene** - the
  default place for the studio, the standalone, and the server - is chosen
  in the Explorer. TeleportService can then move players between the places
  of the project (see [TeleportService](#teleportservice-multi-instance)).
- **The project's `assets` folder takes priority** when the project loads,
  so a local copy of an asset wins over anything fetched.
- **Assets auto-cache into the project only on success** (HTTP 200), never
  on failure. Creating a project force-recrawls its assets - including
  script-referenced asset IDs and StarterCharacter assets - so everything
  the game needs is pulled down into the project while you still have
  network access. Export-time crawling skips IDs already crawled in the
  project; a manual Re-crawl (or creating the project) forces a fresh pass.
- **Standalones export only from an Offline Project**, and an export packs
  **every** `.rbxl` and **every** asset file in the project, even
  unreferenced ones - including assets a script loads at runtime that were
  crawled during a playtest. If it is in the project, it is in the
  standalone.

### Export profiles

Export profiles live **in the project** (`export-profiles.json`), not in the
studio, so they travel with the game. A profile holds the game name, icon,
creator, the GameId to emulate, the default UserId, display name/username,
whether multiplayer is disallowed, whether to export as a single file, and
more. Profiles can be duplicated with the **Duplicate** button, and the
profile icon is embedded as the Windows executable's `.ico`.

The first time you open the export profiles, a disclaimer reminds you that
standalones are for personal use and preservation, cannot be publicly
distributed or monetized, and include the `contents` folder - with a
10-second delay before the acknowledgement button can be pressed. See the
[legal notice](#legal-notice-about-standalones-no-distribution-is-permitted)
above; it is not boilerplate, it is the deal.

### Contents and `gameasseting`: fully offline assets

The studio's `contents` folder is copied into every export, and at export
time the game's assets are crawled into `contents/gameasseting`. A standalone
loads assets **only** from there and cannot fetch anything from the
internet - no asset delivery, no thumbnails, no avatar lookups. That is what
makes the export a true standalone instead of a launcher, and also why the
`contents` folder cannot be shared publicly (see the legal notice).

One honest caveat: this repository contains no Roblox Studio content, but on
first launch the studio downloads about 60 MB of proprietary Studio built-in
content (PlayerScripts, character bodies, fonts, textures, sounds) from
Roblox's CDN, and that material ends up in the `contents` folder of an
export. A standalone therefore cannot simply be bundled and handed out as if
all of it were yours - another reason distribution is not permitted.

### Protection (always on, no opt-outs)

Protection is mandatory in every export; there are no checkboxes to turn it
off.

- Every `.rbxl` is **embedded in the exported binary**, scripts are
  **pre-compiled to bytecode with their source stripped**, and the payload
  is **obfuscated/encrypted** with a key computed fresh at every studio
  start, unique each time. Exports made with the old constant key are
  rejected and must be re-exported.
- The payload is **memory-only**: there is no cache folder and no exposed
  `.rbxl` on disk, in single-file and folder exports alike. Places load into
  memory and only requested files are materialized, in memory. In folder
  exports, `contents/gameasseting` assets stay on disk beside the executable
  (inside the APK on Android), served from there.
- This is harder decompilation, not impossible decompilation - the key is in
  the binary. Treat it as a lock on a diary, not a vault, and not as DRM.
- Known gap: path-based local asset lookups cannot see in-memory assets;
  byte-based lookups can.

### Export templates and platforms

Standalones are built from prebuilt player templates, Godot-style: the
exporter takes the template for the target platform and injects your game's
protected payload into it.

| Platform | Templates | Status |
|---|---|---|
| Windows | Client + Server | Supported; connected-guest teleport confirmed on real Windows hardware |
| Linux | Client + Server | Supported |
| macOS | Client, single-file `.app` only | **Unproven:** never built or run yet (see below) |
| Android | Client APK (all architectures), no Server | **Unproven on device:** template compiles, not yet device-tested (see below) |

There are **no Web standalones** (removed completely; already-exported
`.html` games still run, and old Web export profiles migrate to Windows) and
**no iOS standalone** platform. The upstream web studio and mobile studio
apps are unaffected.

Honest status notes, because compile success is not proof:

- **macOS:** the standalone is a single-file `.app` using the same native
  player shell as Windows/Linux, so menu, DataStores, TeleportService,
  assets and loading match by construction - but it has **never been built
  or run**. The Mac template is not built in CI (mac runners queue, time out
  and abort otherwise-successful runs); build it locally on a Mac with Xcode
  command-line tools, or cross-build from Linux with a self-obtained Darwin
  SDK, and drop the template into `templates/`. Exports are unsigned unless
  a signing tool (`codesign` on macOS, or `rcodesign`) is available, and an
  unsigned `.app` likely will not launch on Apple Silicon until it is signed
  (for example `codesign --force --deep --sign - Game.app` on a Mac).
- **Android:** the APK covers all architectures with no Server template, and
  has standalone parity with the desktop player (same menu, loading and
  Teleporting screens, generated UserId, `IsStudio` false, no crawling or
  fetching, client teleport by disconnect/reconnect, emulated purchase
  prompt, debug logs off by default). The template **compiles** in CI, but
  boot, menu, teleport, DataStores and text input on a real device are
  **not yet proven**. A per-computer signing key is generated automatically
  on first studio start and renewed as needed.

## The standalone runtime

An exported game is a trimmed player, not the studio: no Studio GUIs, no
asset crawling (that happens at export time only), studio detection
(`IsStudio`) is false, and the developer console cannot send server commands.

- **Main menu:** **Play**, **Play Offline**, **Connect**, **Config** - in
  that order, with the game's icon and name and its creator underneath. If
  the export profile disallows multiplayer, **Play** and **Connect** are
  removed. Leaving a game, as host or client, unloads it and returns to the
  main menu.
- **Play** starts the game and a server together, so others can join you.
  **Play Offline** runs with no ports and no networking at all. **Connect**
  joins a server by IP and port. **Config** changes your name, display name
  and UserId, if the profile allows it.
- **Server template:** the client, headless - no main menu, and it opens a
  console on Windows. A client can join a Server standalone on UDP port
  `53640`; the game name, creator and GameId must match.
- **Identity stays local.** Standalones never request real user-ID or avatar
  information; only the established name/display name is used. If the
  profile's default UserId is empty, the standalone generates a persistent
  10-digit UserId on startup.
- **Purchases are emulated.** The purchase prompt reads exactly: "This
  purchase is emulated, you will not be charged. Enjoy :)".
- **Debug logs are off by default.** No log file and no crash reports are
  written unless the profile's Debug logs option is enabled or the game is
  started with `--debug-logs`. When enabled, logs and crash files live
  beside the executable (app-private storage on mobile), never in a shared
  studio directory.

### Local DataStores

DataStores are implemented locally, on disk - no cloud, no account.

- In the studio, the savefile lives in the Offline Project folder. It is
  **not bundled into exports**: a fresh standalone starts with empty
  DataStores, and players' saved data is never shipped with the game.
- In a standalone, the savefile lives beside the executable on Windows/Linux
  (single-file and folder exports alike), inside the `.app` on macOS, and in
  app-private storage on Android.
- The savefile is created **lazily, only on the first actual write** - a game
  that never uses DataStores leaves no blank savefile behind. Writes go
  through a queue so concurrent writes cannot corrupt it, and if the
  location is read-only (for example, running from a DVD) the game prints a
  message and keeps running instead of crashing.

### TeleportService (multi-instance)

Teleporting to a PlaceId loads the matching `<PlaceId>.rbxl` from the
project behind a loading screen, fully unloading the previous place. In
**Play Offline** this is a plain local unload/load with no networking. In
multiplayer, the export profile chooses one of three modes:

1. **MultiInstance (default):** the host runs a separate replication
   instance for the destination place on the same port. Anyone teleported
   to the same place meets in that instance; when it empties, it unloads
   like a real server shutting down. A connected guest reaches it by
   disconnecting, seeing the Teleporting screen, and reconnecting while
   declaring the target PlaceId - joining the destination exactly like a
   normal join, with the host simulating it. The Server template always
   uses this mode.
2. **Host teleports all:** when the host teleports, everyone moves with
   them; nobody else can teleport.
3. **Local teleport:** the destination place loads locally for whoever
   teleported, while the host keeps hosting the main place. The connection
   and DataStores stay alive, so replication resumes on return; if everyone
   including the host has left, the original place unloads.

Still open: TeleportData/options, reserved/private servers, teleporting to
a PlaceId with no file in the project, teleporting while connected via
**Connect**, and per-place DataStore/replication scoping with several
instances on one host. The default mode's connected-guest teleport is
confirmed on Windows; the Local and Host-teleports-all modes are not yet
proven with two clients.

## Studio changes in this fork

On top of upstream rustudio, this fork changes the studio itself:

- **Publish/Save to Roblox is removed**, and official Team Create is
  replaced by **local Team Create**: host or join from the studio home page,
  with whole-place sync only - no auth, no presence. Host discovery,
  passwords, permissions and save ownership are still open.
- **Roblox login/token is kept**, because official asset delivery needs it:
  public assets work signed out, while private, inventory and avatar assets
  need a signed-in session. Signing in is for fetching assets into your
  project, not for publishing.
- **Asset Server:** an alternative asset endpoint (Files tab popup) where
  you enter a protocol and full prefix such as
  `http://localhost:8000/v1/asset?id=` and every asset request appends just
  the ID. It sits alongside official delivery; batch/version endpoints are
  not covered.
- **Project Tree** replaces the Rojo tab, showing the Offline Project
  structure and switching between its place files.
- Copy during a playtest works (copy, for example, a character, stop the
  playtest, and paste it). Anticheat motion kicks and the microphone button
  in chat are removed. Mouse behavior is the original upstream behavior,
  quirk included.

## The editor (upstream rustudio)

Underneath the standalonization, this is still rustudio: a native Linux,
Windows, macOS, Android, iOS & Web Roblox Studio replacement written in
Rust. Open, edit and save Roblox places, press Play and run them with real
Luau, physics, characters and GUIs, without Wine.

- **Editor:** Explorer, Properties, Output, Asset Manager, move/scale/rotate
  tools, native 2D `ScreenGui` editing gizmos, Animation Editor (with Split
  View), terrain brushes, pop-out panels, Command Palette, Auto-Recovery,
  undo/redo, cross-platform Roblox Studio clipboard interop, and Studio's
  menus and shortcuts.
- **Script Editor:** syntax highlighting, Roblox Studio Code Assist
  autocomplete (`Alt+\`), optional Vim mode, and a live Luau Bytecode &
  Native CodeGen inspector.
- **Mobile & Touch:** native Android and iOS studio apps plus a touch-ready
  Web UI, with a dedicated Mobile UI, Virtual Cursor (Box & Full-Screen
  Trackpad modes), floating Virtual Keyboard, two-gizmo & pinch-to-scale
  touch editing, and USB/Bluetooth keyboard and mouse support.
- **Files:** `.rbxl` / `.rbxlx` places, `.rbxm` / `.rbxmx` models, FBX/OBJ
  import, and Rojo/Argon-style project folders
  (`File > Save as Project Folder…`) - alongside this fork's Offline
  Projects, which are what standalones export from.
- **Export Model and Assets** - select one or more objects and choose
  **File > Export Model and Assets (.zip)**. The ZIP contains `model.rbxm`,
  available media grouped by type, and a `manifest.json` mapping properties
  to files or download errors; the model keeps its original asset
  references and media stays in its original format. For individual files,
  right-click an instance in Explorer and open **Save / Export**. (This is
  separate from standalone export.)
- **Play, Multi-Client & Server Authority:** Play / Run with separate server
  and client, **Server & Clients** local multi-client playtesting (`0–8`
  simulated players), **Server Authority** (60 Hz fixed simulation, client
  prediction, rollback, and instance stitching), Device Simulator, remotes,
  physics following Studio's solver, R15/R6 characters, sounds, tweens, 2D
  and 3D GUIs, and teleports between places of the same experience.
- **Luau:** the real Luau VM with most of the engine API real games use
  ([what's missing](docs/ENGINE-GAPS.md)).
- **Rendering:** wgpu (Vulkan, Metal, DX12, OpenGL/GLES, WebGPU/WebGL2), with
  lighting, cached local-light shadows, sky, atmosphere, Fire/Smoke/particles,
  materials, meshes, and terrain tuned against Studio. ReShade FX effects run
  over the 3D view in Edit and Play (Window > 3D > ReShade Effects; bring
  your own `.fx` files; desktop with Vulkan, Metal or DX12).
- **Plugins, Addons & Toolbox:** Studio plugins run in the editor (local or
  from the Creator Store, with two-way Roblox cloud plugin sync and Web
  support), a built-in [Addons & Themes](docs/EDITOR-THEMES.md) system
  (Studio Dark/Light, Catppuccin Mocha, One Dark, Rosé Pine, Monokai, High
  Contrast, Retro 2013, Modern & Classic Studio Icon packs, Modern Color
  Picker, and custom Luau/declarative addons), and Toolbox search for the
  Creator Store and your inventory.
- **AI Assistant & MCP server:** built-in AI Assistant (Roblox Studio
  Assistant and BYOK providers) that loads your own skills from
  `rustudio/skills/<name>/SKILL.md` in your local data folder (on Linux
  `~/.local/share`) the way Studio's Assistant does (turn each on or off, or
  open the folder, from the Assistant's ⋯ menu), plus an MCP server so
  external AI agents can read and edit an open place, run Luau, inspect
  bytecode, capture profiles, upload assets, press Play and send input
  (`rustudio mcp`).
- **Profiler:** MicroProfiler window (`Ctrl+F6`), Pixel Path Inspector (GPU
  passes, 3D ray stack, and 2D GUI inspection), and command-line captures
  ([docs/PROFILING.md](docs/PROFILING.md)).

This project is still early, so help is welcome: contributions, bug reports
and questions on the [Discord](https://discord.gg/pdVZpADpWr), or support
upstream development on [Ko-fi](https://ko-fi.com/beebit).

## Install

For upstream rustudio, download the latest build from the
[releases page](https://github.com/rustudio-org/rustudio/releases) (or
[web.rustudio.org/mobile](https://web.rustudio.org/mobile) for Android & iOS):

- **Linux (x86_64 & ARM64):** extract the archive for your architecture and
  run `./install.sh`. It installs into `~/.local` and adds rustudio to your
  app launcher. Run it again from a newer archive to upgrade;
  `./install.sh --uninstall` removes it.
- **Windows (x64):** extract the ZIP and double-click `install.cmd` (no admin
  rights needed), or run `rustudio.exe` directly as a portable copy.
  `uninstall.cmd` in the install folder removes it.
- **macOS 11+ (Apple Silicon and Intel):** unzip, move `rustudio.app` to
  Applications, and the first time right-click it > **Open** (ad-hoc signed,
  not notarized).
- **Android (9+):** download the APK from
  [web.rustudio.org/mobile](https://web.rustudio.org/mobile) or GitHub
  Releases - `rustudio-*-arm64-v8a.apk` for most 64-bit phones and tablets
  (`armeabi-v7a` for 32-bit ARM devices, `x86_64` for emulators/Chromebooks).
  Future updates install in-app.
- **iOS / iPadOS (16+):** download `rustudio-*-ios.ipa` (ad-hoc signed, no
  JIT required) from [web.rustudio.org/mobile](https://web.rustudio.org/mobile)
  or GitHub Releases and sideload it with SideStore, AltStore, Sideloadly,
  KSign, or Feather.
- **Web (desktop & mobile browsers):** try it at
  [web.rustudio.org](https://web.rustudio.org), or download
  `rustudio-web.tar.gz` and run `./start.sh` to self-host
  ([docs/WEB.md](docs/WEB.md)).

Uninstalling keeps your projects, settings, sign-in and downloaded content.
Downloaded desktop and Android builds check for updates on start (verified
against SHA-256 checksums); set `RUSTUDIO_NO_UPDATE_CHECK=1` to turn that off.

For **this fork**, with the offlination features and the player templates
packed in, build from source (below) or run the GitHub Actions workflows:
**all workflows are dispatch-only** - they never run on push, pull request
or commit. Dispatching a studio build lets you pick the studio platform
(Windows/Linux/Mac on native runners); the standalone templates are compiled
and packed into the studio package, uploaded as workflow artifacts. The
upstream Android/iOS workflows build the studio only, not standalone
templates.

### Build from source

You need Rust 1.95 or newer and a GPU with Vulkan or OpenGL (Metal on
macOS). On Debian/Ubuntu, install `pkg-config`, `libasound2-dev`, and
`libudev-dev`.

```sh
git clone <this repository>
cd rustudio-standalonization
cargo build --release
./target/release/rustudio --demo # sample scene
./target/release/rustudio my_place.rbxl # open a place
```

- **Linux:** `./install.sh` builds and installs for your user (`--no-build`
  installs an existing `target/release/rustudio`; `--help` for more).
- **Windows:** local builds must link with clang + `ld.lld`, statically, via
  `tools/standalone/build-windows.sh`, producing a binary with zero DLL
  dependencies. Do not use the default mingw GNU linker for this - it
  produces a binary that crashes before `main`.
- **macOS studio:** `tools/macos/bundle.sh` builds `rustudio.app`
  (`--universal` for Apple Silicon + Intel). The Mac standalone template is
  built locally as described under
  [Export templates and platforms](#export-templates-and-platforms).
- **Android studio:** `tools/android/build-apk.sh` builds a signed APK using
  Android SDK 35, NDK 27, and JDK 17 (no Gradle required; supports
  `--arm64`, `--arm32`, `--x86_64`, `--universal`).
- **iOS studio:** `tools/ios/bundle.sh` builds `rustudio-*-ios.ipa` on macOS
  with Xcode and XcodeGen (`--sim` for the iOS Simulator).
- **Web studio:** see [docs/WEB.md](docs/WEB.md) (`wasi-sdk` + `trunk`).
- **Standalone player:** build it with `cargo build -p rustudio-player`;
  the export templates are built from it by the scripts in
  `tools/standalone/` and by the dispatch-only workflows.

### Studio content

On first launch rustudio downloads Roblox Studio's built-in content (default
characters, player scripts, fonts, textures, sounds; about 60 MB) from
Roblox's CDN. Run `rustudio --install-studio-content` to fetch or update it
ahead of time. If you already have Studio installed (e.g. through
[Vinegar](https://vinegarhq.org), or `RobloxStudio.app` on a Mac), rustudio
can use that instead:

```sh
export RUSTUDIO_STUDIO_DIR=~/.var/app/org.vinegarhq.Vinegar/data/vinegar/versions/version-XXXX
```

Remember that this content is Roblox's, not yours: it lands in the
`contents` folder of any standalone you export, which is one more reason
standalones must not be distributed.

## Platforms

Studio platforms (upstream):

| Platform | Status |
|---|---|
| Linux x86_64 (Wayland or X11) | Supported |
| Linux ARM64 (Wayland or X11) | Supported (CI-built & packaged) |
| Windows x86_64 (MSVC) | Supported (tested on Windows 11) |
| macOS 11+ (Apple Silicon and Intel) | Supported (universal `.app`, tested on Apple Silicon) |
| Android 9+ (ARM64, ARM32, x86_64) | Supported (native APK via [Releases](https://github.com/rustudio-org/rustudio/releases) & [web.rustudio.org/mobile](https://web.rustudio.org/mobile), in-app updates) |
| iOS / iPadOS 16+ | Supported (sideloadable `.ipa`, CI-built, no JIT required) |
| Web (WASM - WebGPU / WebGL2) | Supported ([web.rustudio.org](https://web.rustudio.org) & self-hosted; desktop + mobile browsers) |

Standalone export platforms are listed under
[Export templates and platforms](#export-templates-and-platforms): Windows
and Linux (Client + Server), macOS (single-file `.app`, unproven), Android
(APK, unproven on device). No Web standalones, no iOS standalones.

- **Windows:** data and caches live in `%LOCALAPPDATA%\rustudio`, settings
  in `%APPDATA%\rustudio`. Video playback is off. Requires the Microsoft
  Visual C++ 2015–2022 Redistributable (x64) if not already installed.
- **macOS:** data and settings live in
  `~/Library/Application Support/rustudio`, caches in
  `~/Library/Caches/rustudio`. Shortcuts follow Studio for Mac. Video
  playback needs `brew install libvpx opus`.
- **Android:** supports Vulkan and OpenGL ES 3, in-app APK updates, SAF file
  saving, and hardware USB/Bluetooth keyboards and mice.
- **iOS / iPadOS:** sideloadable universal `.ipa` with Files/Share Sheet
  import, hardware keyboard support, and background Team Create keepalive.

## Signing in

Everything works signed out except fetching private assets. To open your own
places or private assets, use the account button at the top right and choose
**Sign in with your browser**, or paste your `.ROBLOSECURITY` cookie. On
desktop, rustudio keeps the session in your system keyring (the Keychain on
macOS); on hosted [web.rustudio.org](https://web.rustudio.org), sign in with
`.ROBLOSECURITY` (stored locally in browser storage). In this fork, signing
in exists so official asset delivery can fetch your assets into your Offline
Project - publishing back to Roblox is removed. See
[docs/AUTH.md](docs/AUTH.md) and [docs/WEB.md](docs/WEB.md).

## Docs

- [WEB.md](docs/WEB.md): browser build (WASM), self-hosting, and `web.rustudio.org` architecture
- [DEVELOPING.md](docs/DEVELOPING.md): workspace layout, command-line options and tests
- [ENGINE-GAPS.md](docs/ENGINE-GAPS.md): engine API that's still missing
- [TEAMCREATE.md](docs/TEAMCREATE.md): Team Create
- [AUTH.md](docs/AUTH.md): Roblox sign-in and session storage
- [PROFILING.md](docs/PROFILING.md): profiler captures and the CLI that reads them
- [MATERIALS.md](docs/MATERIALS.md): where material textures come from
- [STUDIO-PANELS.md](docs/STUDIO-PANELS.md): panels and pop-out windows
- [UI-PARITY.md](docs/UI-PARITY.md): how the UI was matched to Studio

## License

Licensed under the [GNU General Public License v3.0](LICENSE)
(`GPL-3.0-only`). Forks and derivative works must remain under GPL-3.0,
preserve copyright and license notices, and clearly state any changes made.
Vendored crates in `vendor/` keep their own licences.

This repository doesn't redistribute Roblox Studio or its content. Studio's
built-in content is downloaded from Roblox's own CDN onto your machine on
first launch. rustudio is an independent project, not made, endorsed or
supported by Roblox Corporation; "Roblox" and "Roblox Studio" are trademarks
of Roblox Corporation. And, once more because it matters: standalones are
for personal preservation - **no public distribution, no monetization.**
