//! Standalone runtime (Slice C): an exported game running from the player
//! binary with an embedded payload (`rustudio-standalone` crate).
//!
//! Startup: if the current exe carries a payload (or `--standalone-payload
//! <file>` is given, a dev override), the player enters standalone mode.
//! Nothing from the payload is extracted to disk: embedded places are
//! parsed from memory, and a single-file export's bundled assets and
//! contents are served from memory through `rustudio_core::studio_vfs`
//! (the same in-memory registry the web build uses) — there is no
//! `.standalone-cache` and no exposed `.rbxl`. A folder export keeps
//! using its `contents/` (with `contents/gameasseting/`) beside the exe
//! exactly as shipped. The one exception is `embed_places` off, an
//! explicit opt-out that writes `places/<PlaceId>.rbxl` beside the exe
//! at export time; those are read back from there. Assets resolve
//! offline only, the DataStore savefile lives beside the exe,
//! `RunService:IsStudio()` is false, the dev console cannot send server
//! commands, and there are no studio panels/profiler.
//!
//! Client template: joinscript-style menu (Play / Play Offline / Connect /
//! Config, in that order; Play and Connect vanish when the profile
//! disallows multiplayer). Play hosts a server on the default port and
//! joins it locally; Play Offline opens no sockets at all; Connect joins
//! a standalone server by ip:port; Config edits username/display/UserId
//! when the profile allows it, persisted beside the exe (read-only
//! tolerant). Leaving a game returns to the menu.
//!
//! Server template: no menu, headless, listening on `--port`
//! (default [`DEFAULT_PORT`]) with no place instance running until
//! the first join/teleport creates one on demand (the main place
//! included: an empty instance unloads like any other), console
//! log lines on stdout, stdin lines run as server Luau in the
//! main instance when one is running (`quit`/`stop` shuts down).
//!
//! TeleportService: solo/offline unloads and loads the sibling
//! `<PlaceId>.rbxl` from the payload with a loading screen. Multiplayer
//! default (MultiInstance, also the only server-template mode): the host
//! runs a separate replication instance per place on the same
//! listener/port; a teleported guest disconnects, shows the
//! Teleporting screen, and reconnects declaring the destination
//! place in its hello handshake, joining that instance exactly like
//! a normal join (existing replication untouched; the disconnect
//! guarantees the old place fully unloads), and empty instances
//! unload. HostTeleportsAll moves
//! everyone with the host and rejects other teleports; LocalTeleport
//! loads the place locally for the teleported player while the
//! connection stays open for the return (other players who teleport to
//! the same place do NOT meet there — each loads their own copy; that is
//! the known limit of this mode). A missing place file fires
//! TeleportInitFailed and the player stays. Every teleport shows the
//! loading screen (same logo as the menu) for at least 300 ms and at
//! least two drawn frames before it proceeds or completes visually;
//! offline teleports keep their existing 500 ms. When the profile sets
//! no default UserId, a random 10-digit one is generated once and
//! persisted in the standalone config, so the player keeps the same
//! identity across launches (a Config edit overrides it).

/// Wasm (web studio play) has no standalone mode: the same surface
/// as the native module, always inactive.
#[cfg(target_arch = "wasm32")]
mod web {
    use rustudio_core::doc::Document;

    use crate::game::Game;

    pub type Identity = (String, String, i64);

    pub fn local_identity() -> Option<Identity> {
        None
    }

    pub fn slot_identity(_game: &Game) -> Option<Identity> {
        None
    }

    pub fn is_active() -> bool {
        false
    }

    pub fn place_exists(_place_id: u64) -> bool {
        false
    }

    pub fn place_document(_place_id: u64) -> Option<Document> {
        None
    }
}
#[cfg(target_arch = "wasm32")]
pub use web::*;

#[cfg(not(target_arch = "wasm32"))]
mod imp {
    use std::collections::HashMap;
    use std::io::Write as _;
    use std::net::SocketAddr;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex, OnceLock, RwLock};
    use std::time::{Duration, Instant};

    use rustudio_core::doc::Document;
    use rustudio_engine::play_teleport::{Arrival, Request};
    use rustudio_engine::runtime::RunMode;
    use rustudio_engine::standalone::TeleportMode as EngineTeleportMode;
    use rustudio_standalone::{Payload, TemplateKind, TeleportMode};

    use crate::game::{Game, GameHost};
    use crate::play::network::{tick_host, Network, Peer, PeerLink};
    use crate::play_link::Listener;

    /// Default standalone server port (Play hosting, Connect prefill,
    /// server template without `--port`). UDP/QUIC, like Network Play.
    pub const DEFAULT_PORT: u16 = 53640;

    pub type Identity = (String, String, i64);

    #[derive(Clone, serde::Serialize, serde::Deserialize, Default)]
    #[serde(default)]
    struct Config {
        username: String,
        display_name: String,
        user_id: i64,
        /// Generated 10-digit UserId, minted on first startup when the
        /// profile sets no default and persisted here so the identity
        /// is stable across launches (`detect` / `save_config`,
        /// `standalone-config.json` beside the exe).
        generated_user_id: i64,
        port: u16,
        connect_host: String,
        connect_port: u16,
    }

    /// Generated UserIds are 10-digit (fits the i64 identity type).
    const GENERATED_USER_ID_MIN: i64 = 1_000_000_000;
    const GENERATED_USER_ID_MAX: i64 = 9_999_999_999;

    fn is_generated_user_id(id: i64) -> bool {
        (GENERATED_USER_ID_MIN..=GENERATED_USER_ID_MAX).contains(&id)
    }

    /// OS-random 10-digit UserId.
    fn random_user_id(rng: &mut impl rand::Rng) -> i64 {
        rng.gen_range(GENERATED_USER_ID_MIN..=GENERATED_USER_ID_MAX)
    }

    /// Stable stand-in `game.CreatorId` for a profile with no default
    /// UserId: derived only from the game identity in the payload, so
    /// every copy (host, guest, server) presents the same creator and
    /// no player's generated UserId collides with it in practice. A
    /// locally hosted session overrides it with the host's identity
    /// (see `creator_is_local_identity`); guests keep this one, so a
    /// guest never looks like the game's owner.
    fn derived_creator_id(game_id: u64, main_place_id: u64, game_name: &str, creator: &str) -> i64 {
        let mut h: u64 = 0xcbf29ce484222325;
        for b in game_id
            .to_le_bytes()
            .iter()
            .chain(main_place_id.to_le_bytes().iter())
            .chain(game_name.as_bytes())
            .chain(creator.as_bytes())
        {
            h ^= u64::from(*b);
            h = h.wrapping_mul(0x100000001b3);
        }
        let span = (GENERATED_USER_ID_MAX - GENERATED_USER_ID_MIN + 1) as u64;
        GENERATED_USER_ID_MIN + (h % span) as i64
    }

    /// Where the default identity's UserId comes from at startup.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum UserIdSource {
        /// The profile sets a default: it wins, nothing is generated.
        Profile(i64),
        /// A previously generated id persisted in the config.
        Stored(i64),
        /// No profile default and no usable stored id: generate one
        /// and persist it in the config.
        GenerateAndPersist,
    }

    fn user_id_source(profile_default: i64, stored_generated: i64) -> UserIdSource {
        if profile_default != 0 {
            UserIdSource::Profile(profile_default)
        } else if is_generated_user_id(stored_generated) {
            UserIdSource::Stored(stored_generated)
        } else {
            UserIdSource::GenerateAndPersist
        }
    }

    /// Minimum time the teleport loading screen stays up (and at least
    /// two drawn frames) before a teleport proceeds or completes
    /// visually, in every mode. Never slept through in a frame: the
    /// request/notice/completion is parked until the gate opens.
    const TELEPORT_MIN_LOADING: Duration = Duration::from_millis(300);

    /// Loading-screen display gate: when it started, how many frames
    /// the overlay has actually drawn, and the minimum display time.
    #[derive(Clone, Copy)]
    struct LoadingGate {
        since: Option<Instant>,
        frames_drawn: u32,
        min: Duration,
    }

    impl LoadingGate {
        fn new() -> Self {
            Self { since: None, frames_drawn: 0, min: Duration::ZERO }
        }

        /// Starts (or continues) a loading display. Re-showing while
        /// already up (teleport phases: parked, forwarded, notice,
        /// joined) keeps the original start and frame count, so the
        /// minimum is measured from when the player first saw it.
        fn show(&mut self, min: Duration, now: Instant) {
            if self.since.is_none() {
                self.since = Some(now);
                self.frames_drawn = 0;
                self.min = min;
            } else if min > self.min {
                self.min = min;
            }
        }

        fn note_frame(&mut self) {
            self.frames_drawn = self.frames_drawn.saturating_add(1);
        }

        /// The minimum display has been satisfied: enough time AND at
        /// least two frames actually drawn. A zero minimum (joining,
        /// leaving) is always satisfied.
        fn met(&self, now: Instant) -> bool {
            if self.min.is_zero() {
                return true;
            }
            self.frames_drawn >= 2
                && self.since.is_some_and(|since| now.duration_since(since) >= self.min)
        }

        fn elapsed(&self, now: Instant) -> Duration {
            self.since.map_or(Duration::ZERO, |since| now.duration_since(since))
        }

        fn clear(&mut self) {
            *self = Self::new();
        }
    }

    /// Timestamped teleport phase diagnostic, only when Debug logs
    /// are on (export profile or `--debug-logs`): stderr plus
    /// `standalone.log` beside the exe / in app-private storage
    /// (best effort, read-only tolerant). Off: nothing printed,
    /// nothing written, anywhere.
    fn teleport_log(rt: &Runtime, phase: &str) {
        if !rt.debug_logs {
            return;
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let line = format!("[teleport {now}] {phase}");
        eprintln!("{line}");
        use std::io::Write as _;
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(rt.storage_dir.join("standalone.log"))
        {
            let _ = writeln!(file, "{line}");
        }
    }

    /// Runs a host teleport/join step with panic containment: a
    /// panic while routing a client's teleport reconnect (or
    /// processing a teleport) must not close the host/server —
    /// the client would only see the connection drop. The step is
    /// logged with its phase so a Debug-logs run names where it
    /// died; the host keeps ticking for everyone else.
    fn contain_host_panic<T>(rt: &Runtime, phase: &str, step: impl FnOnce() -> T) -> Option<T> {
        // `recoverable`: a contained panic is handled, not a crash —
        // it must not write a crash report (or print) either.
        match rustudio_core::crash::recoverable(step) {
            Ok(value) => Some(value),
            Err(payload) => {
                let msg = payload
                    .downcast_ref::<&str>()
                    .map(|m| m.to_string())
                    .or_else(|| payload.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "unknown panic".into());
                teleport_log(
                    rt,
                    &format!("host survived panic during {phase}: {msg}"),
                );
                None
            }
        }
    }

    struct Runtime {
        game_name: String,
        creator: String,
        game_id: u64,
        main_place_id: u64,
        default_identity: Identity,
        allow_config_identity: bool,
        allow_multiplayer: bool,
        block_user_id_1: bool,
        /// Effective Sleep Places: the profile value on a Server
        /// template; always true on Client (the option is greyed
        /// out and ignored there).
        sleep_places: bool,
        debug_logs: bool,
        single_file: bool,
        template: TemplateKind,
        teleport_mode: TeleportMode,
        /// (place_id, name, rbxl bytes) for every place in the payload.
        places: Vec<(u64, String, Vec<u8>)>,
        /// Where config/DataStore/debug-log live: beside the exe on
        /// desktop, app-private storage on Android.
        storage_dir: PathBuf,
        config: Mutex<Config>,
        icon_bytes: Option<Vec<u8>>,
        cli_port: Option<u16>,
    }

    static RUNTIME: OnceLock<RwLock<Option<Arc<Runtime>>>> = OnceLock::new();

    fn runtime() -> Option<Arc<Runtime>> {
        RUNTIME
            .get_or_init(|| RwLock::new(None))
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn is_active() -> bool {
        runtime().is_some()
    }

    fn config_identity(rt: &Runtime) -> Identity {
        let cfg = rt.config.lock().unwrap_or_else(|e| e.into_inner());
        if rt.allow_config_identity && !cfg.username.trim().is_empty() {
            let username = cfg.username.trim().to_string();
            let display = if cfg.display_name.trim().is_empty() {
                username.clone()
            } else {
                cfg.display_name.trim().to_string()
            };
            let user_id = if cfg.user_id != 0 { cfg.user_id } else { rt.default_identity.2 };
            (username, display, user_id)
        } else {
            rt.default_identity.clone()
        }
    }

    /// The local player's identity (profile defaults, or Config edits
    /// when the profile allows them).
    pub fn local_identity() -> Option<Identity> {
        runtime().map(|rt| config_identity(&rt))
    }

    /// Identity of the session's active client slot, for player creation.
    pub fn slot_identity(game: &Game) -> Option<Identity> {
        let rt = runtime()?;
        if let Some(s) = game.play.as_ref() {
            if let Some(name) = s.client_names.get(s.active_client).filter(|n| !n.is_empty()) {
                let display = s
                    .client_display_names
                    .get(s.active_client)
                    .filter(|d| !d.is_empty())
                    .cloned()
                    .unwrap_or_else(|| name.clone());
                let user_id = s
                    .client_user_ids
                    .get(s.active_client)
                    .copied()
                    .unwrap_or_else(|| config_identity(&rt).2);
                return Some((name.clone(), display, user_id));
            }
        }
        Some(config_identity(&rt))
    }

    /// Whether the payload carries this place, without parsing it
    /// (teleport routing used to fully parse the destination just to
    /// check, then parse it again to start the instance — deep,
    /// nested work on the ticking thread).
    pub fn place_exists(place_id: u64) -> bool {
        runtime().is_some_and(|rt| rt.places.iter().any(|(id, _, _)| *id == place_id))
    }

    pub fn place_document(place_id: u64) -> Option<Document> {
        let rt = runtime()?;
        let (_, name, bytes) = rt.places.iter().find(|(id, _, _)| *id == place_id)?;
        Document::from_place_bytes(bytes, name.clone()).ok()
    }

    fn bearer_key(rt: &Runtime) -> [u8; 16] {
        // Game-derived join key: keeps other games' clients from joining
        // by accident. Not a secret (it is in every copy of the game).
        let mut h: u64 = 0xcbf29ce484222325;
        for b in rt
            .game_id
            .to_le_bytes()
            .iter()
            .chain(rt.game_name.as_bytes())
            .chain(rt.creator.as_bytes())
        {
            h ^= *b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
        let mut out = [0u8; 16];
        let mut x = h;
        for chunk in out.chunks_mut(8) {
            // splitmix64
            x = x.wrapping_add(0x9e3779b97f4a7c15);
            let mut z = x;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
            z ^= z >> 31;
            chunk.copy_from_slice(&z.to_le_bytes()[..chunk.len()]);
        }
        out
    }

    fn sanitize(rel: &str) -> Option<PathBuf> {
        let mut out = PathBuf::new();
        for part in rel.replace('\\', "/").split('/') {
            if part.is_empty() || part == "." {
                continue;
            }
            if part == ".." || part.contains(':') {
                return None;
            }
            out.push(part);
        }
        (!out.as_os_str().is_empty()).then_some(out)
    }

    /// Asset-id parse for a bundled asset file name (`<id>` or
    /// `<id>.<ext>`, flat — the layout the local asset store lookup
    /// uses). Anything else (subfolders, non-numeric names) was never
    /// reachable by id lookup on disk either.
    fn bundled_asset_id(name: &str) -> Option<u64> {
        if name.contains('/') || name.contains('\\') {
            return None;
        }
        let stem = name.split('.').next()?;
        if stem.is_empty() || !stem.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        stem.parse().ok()
    }

    /// Extension priority mirroring the disk store lookup, so when a
    /// bundle carries both `<id>` and `<id>.png` the in-memory entry is
    /// the one the folder layout would have served.
    fn bundled_asset_priority(name: &str) -> usize {
        const EXTS: [&str; 14] = [
            "", ".mesh", ".png", ".jpg", ".dds", ".wav", ".ogg", ".mp3", ".webm", ".rbxm",
            ".rbxmx", ".anim.rbxm", ".decal.rbxmx", ".fbx",
        ];
        let stem_len = name.split('.').next().map_or(0, str::len);
        let suffix = &name[stem_len..];
        EXTS.iter()
            .position(|ext| *ext == suffix)
            .unwrap_or(EXTS.len())
    }

    /// Serves a single-file payload's bundled contents and assets from
    /// memory, with no disk extraction:
    ///
    /// * Contents go into `rustudio_core::studio_vfs`, which
    ///   `read_studio_file`/`read_studio_text`, `rbxasset://` URI reads
    ///   and the default PlayerScripts loader already consult first
    ///   (`studio_dirs()` returns the VFS root once it is loaded). Root
    ///   layout (`content/`, `ExtraContent/`, ...) is inserted as-is; a
    ///   legacy export that packed only the `content/` subfolder's files
    ///   is mounted under `content/`.
    /// * Assets go into the VFS dynamic asset store by id, which the
    ///   asset fetch paths (`fetch_cached`, `Assets::fetch_inner`,
    ///   prefetch-while-offline) consult before any disk source.
    ///
    /// Returns (contents inserted, assets inserted, assets skipped as
    /// not id-addressable).
    fn install_memory_bundle(
        contents: Vec<(String, Vec<u8>)>,
        assets: Vec<(String, Vec<u8>)>,
    ) -> (usize, usize, usize) {
        let root_layout = contents.iter().any(|(path, _)| {
            let lower = path.to_ascii_lowercase();
            lower.starts_with("content/")
                || lower.starts_with("extracontent/")
                || lower.starts_with("platformcontent/")
                || lower.starts_with("studiocontent/")
                || lower == "reflectionmetadata.xml"
        });
        let mut inserted_contents = 0;
        for (path, bytes) in contents {
            let vfs_path = if root_layout {
                path
            } else {
                format!("content/{path}")
            };
            if rustudio_core::studio_vfs::insert_studio_file(&vfs_path, bytes).is_ok() {
                inserted_contents += 1;
            }
        }
        // Lowest priority first, so the disk-preferred entry wins the
        // by-id slot when a bundle carries several extensions.
        let mut assets = assets;
        assets.sort_by_key(|(name, _)| std::cmp::Reverse(bundled_asset_priority(name)));
        let (mut inserted, mut skipped) = (0, 0);
        for (name, bytes) in assets {
            match bundled_asset_id(&name) {
                Some(id) => {
                    rustudio_core::studio_vfs::insert_rbx_asset(id, Arc::new(bytes));
                    inserted += 1;
                }
                None => skipped += 1,
            }
        }
        (inserted_contents, inserted, skipped)
    }

    /// Detects a standalone payload and, when present, enters standalone
    /// mode (engine flags, offline assets, DataStore dir, memory bundle).
    /// `args` is the full argv; `--standalone-payload <file>` and
    /// `--port <n>` are consumed by the caller.
    pub fn detect(payload_file: Option<PathBuf>, cli_port: Option<u16>, cli_debug_logs: bool) -> Result<Option<StandaloneApp>, String> {
        let payload: Option<Payload> = match &payload_file {
            Some(path) => Some(
                rustudio_standalone::read_payload_from_exe(path)?
                    .ok_or_else(|| format!("no standalone payload in {}", path.display()))?,
            ),
            None => rustudio_standalone::read_payload_from_current_exe()?,
        };
        let Some(payload) = payload else {
            return Ok(None);
        };
        let storage_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.to_path_buf()))
            .unwrap_or_else(|| PathBuf::from("."));
        detect_payload(payload, storage_dir, cli_port, true, cli_debug_logs).map(Some)
    }

    /// Android entry: the payload was read from the APK asset
    /// `standalone-payload.bin` (contents/gameasseting entries merged
    /// in by the caller) and `storage_dir` is app-private storage —
    /// never the native-lib directory, which is read-only. Same
    /// menu/session/teleport/DataStore behavior as the desktop
    /// standalone; there is no Android Server template.
    pub fn detect_android(
        payload: Payload,
        storage_dir: PathBuf,
    ) -> Result<StandaloneApp, String> {
        if payload.manifest.profile.template == TemplateKind::Server {
            return Err("Android standalones are Client only; this payload is a Server template".into());
        }
        std::fs::create_dir_all(&storage_dir)
            .map_err(|e| format!("creating standalone storage {}: {e}", storage_dir.display()))?;
        detect_payload(payload, storage_dir, None, false, false)
    }

    fn detect_payload(
        mut payload: Payload,
        storage_dir: PathBuf,
        cli_port: Option<u16>,
        beside_exe: bool,
        cli_debug_logs: bool,
    ) -> Result<StandaloneApp, String> {
        // A standalone never fetches anything: no Studio-content
        // download, no asset delivery (bundled gameasseting only).
        std::env::set_var("RUSTUDIO_NO_STUDIO_FETCH", "1");
        let profile = payload.manifest.profile.clone();
        let main_place_id = if payload.manifest.main_place_id != 0 {
            payload.manifest.main_place_id
        } else {
            profile.main_place_id
        };
        let storage_dir_early = storage_dir.clone();
        // Embedded places, plus any manifest place kept beside the exe
        // in places/ (profile.embed_places off).
        let mut places: Vec<(u64, String, Vec<u8>)> = payload
            .places
            .iter()
            .map(|(entry, bytes)| (entry.place_id, entry.file_name.clone(), bytes.clone()))
            .collect();
        for entry in &payload.manifest.places {
            if beside_exe && !places.iter().any(|(id, _, _)| *id == entry.place_id) {
                if let Some(rel) = sanitize(&entry.file_name) {
                    if let Ok(bytes) = std::fs::read(storage_dir_early.join("places").join(rel)) {
                        places.push((entry.place_id, entry.file_name.clone(), bytes));
                    }
                }
            }
        }
        if places.is_empty() {
            return Err("standalone payload contains no places".into());
        }
        let main_place_id = if places.iter().any(|(id, _, _)| *id == main_place_id) {
            main_place_id
        } else {
            places[0].0
        };
        // Memory-only runtime: nothing from the payload is extracted.
        // A `.standalone-cache` left by an older build beside the exe
        // (extracted places/contents) is stale and exposed; remove it.
        let stale_cache = storage_dir.join(".standalone-cache");
        if stale_cache.is_dir() {
            let _ = std::fs::remove_dir_all(&stale_cache);
        }
        let icon_bytes = payload.icon.clone().or_else(|| {
            payload
            .assets
            .iter()
            .chain(payload.contents.iter())
            .find(|(path, _)| {
                let lower = path.to_ascii_lowercase();
                lower.contains("icon")
                    && (lower.ends_with(".png") || lower.ends_with(".jpg") || lower.ends_with(".jpeg"))
            })
            .map(|(_, bytes)| bytes.clone())
        });
        let bundled_in_payload = !payload.assets.is_empty() || !payload.contents.is_empty();
        if bundled_in_payload {
            // Single-file: bundled contents/assets serve from memory
            // (studio_vfs). Standalone-offline still needs a directory
            // to turn bundle-only mode on; point it at a path that is
            // never created, so no disk folder can shadow the bundle
            // and nothing is written. (Path-based lookups that need a
            // real file — `local_asset_path`, `cached_bytes`,
            // `reachable` in rustudio-core — do not see in-memory
            // assets; the byte fetch paths all do. See slice report.)
            let (contents, assets, skipped) = install_memory_bundle(
                std::mem::take(&mut payload.contents),
                std::mem::take(&mut payload.assets),
            );
            if profile.debug_logs || cli_debug_logs {
                if skipped > 0 {
                    eprintln!(
                        "standalone: {skipped} bundled asset file(s) are not id-addressable and were skipped"
                    );
                }
                eprintln!(
                    "standalone: serving {contents} contents file(s) and {assets} asset(s) from memory"
                );
            }
            rustudio_core::assets::set_standalone_offline(Some(
                storage_dir.join(".standalone-memory-only"),
            ));
        } else if profile.single_file || !beside_exe {
            // Single-file with nothing bundled: still offline and
            // bundle-only, with no disk contents folder consulted.
            rustudio_core::assets::set_standalone_offline(Some(
                storage_dir.join(".standalone-memory-only"),
            ));
        } else {
            // Folder export: contents/ (with gameasseting/) beside the
            // exe is used exactly as shipped, untouched.
            let contents = storage_dir.join("contents");
            rustudio_core::assets::set_standalone_offline(Some(
                contents.join("gameasseting"),
            ));
            // Bundled contents (PlayerScripts etc.) resolve from the
            // export's contents folder. Root layout:
            // contents/{content,ExtraContent,PlatformContent}. Legacy
            // exports packed only the content/ subfolder's files
            // directly under contents/; point content_dir at that
            // instead of falling back to whatever Studio content this
            // machine has.
            if contents.join("ExtraContent/scripts/PlayerScripts").is_dir() {
                std::env::set_var("RUSTUDIO_STUDIO_DIR", &contents);
                if contents.join("content").is_dir() {
                    std::env::set_var("RUSTUDIO_CONTENT_DIR", contents.join("content"));
                }
            } else if contents.join("fonts").is_dir() || contents.join("textures").is_dir() {
                std::env::set_var("RUSTUDIO_CONTENT_DIR", &contents);
            }
        }
        // A profile with no GameId still emulates a published game:
        // the main place stands in as the universe, so `game.GameId`
        // is never the unpublished 0 (scripts gate saving on the
        // published identity) and the DataStore savefile is scoped to
        // this game instead of a shared scratch name. An existing
        // scratch savefile is picked up by the data domain's legacy
        // fallback load, so nothing already saved is orphaned.
        let effective_game_id = if profile.game_id != 0 {
            profile.game_id
        } else {
            main_place_id
        };
        let (creator_id, creator_is_local_identity) = if profile.default_user_id != 0 {
            (profile.default_user_id, false)
        } else {
            (
                derived_creator_id(
                    effective_game_id,
                    main_place_id,
                    &profile.game_name,
                    &profile.creator,
                ),
                true,
            )
        };
        rustudio_engine::runtime::domains::data::set_datastore_savefile_dir(Some(storage_dir.clone()));
        rustudio_engine::standalone::set_datastore_savefile_dir(Some(storage_dir.clone()));
        rustudio_engine::standalone::set_standalone(rustudio_engine::standalone::StandaloneConfig {
            game_id: effective_game_id,
            place_ids: places.iter().map(|(id, _, _)| *id).collect(),
            teleport_mode: match profile.teleport_mode {
                TeleportMode::HostTeleportsAll => EngineTeleportMode::HostTeleportsAll,
                TeleportMode::LocalTeleport => EngineTeleportMode::LocalTeleport,
                TeleportMode::MultiInstance => EngineTeleportMode::MultiInstance,
            },
            server_template: profile.template == TemplateKind::Server,
            creator_id,
            creator_is_local_identity,
            block_user_id_1: profile.block_user_id_1,
        });
        let mut config = std::fs::read_to_string(storage_dir.join("standalone-config.json"))
            .ok()
            .and_then(|text| serde_json::from_str::<Config>(&text).ok())
            .unwrap_or_default();
        // No profile default UserId: a generated 10-digit id, persisted
        // in the config so it is the same across launches. A Config
        // edit still overrides it (config_identity), and a profile
        // default, when set, wins and nothing is generated.
        let (default_user_id, generated_now) =
            match user_id_source(profile.default_user_id, config.generated_user_id) {
                UserIdSource::Profile(id) => (id, false),
                UserIdSource::Stored(id) => (id, false),
                UserIdSource::GenerateAndPersist => {
                    let id = random_user_id(&mut rand::rngs::OsRng);
                    config.generated_user_id = id;
                    (id, true)
                }
            };
        let username = if profile.default_username.trim().is_empty() {
            "Player".to_string()
        } else {
            profile.default_username.trim().to_string()
        };
        let display = if profile.default_display_name.trim().is_empty() {
            username.clone()
        } else {
            profile.default_display_name.trim().to_string()
        };
        let rt = Arc::new(Runtime {
            game_name: if profile.game_name.trim().is_empty() {
                "Game".to_string()
            } else {
                profile.game_name.clone()
            },
            creator: profile.creator.clone(),
            game_id: effective_game_id,
            main_place_id,
            default_identity: (username, display, default_user_id),
            allow_config_identity: profile.allow_config_identity,
            allow_multiplayer: profile.allow_multiplayer,
            block_user_id_1: profile.block_user_id_1,
            sleep_places: profile.sleep_places || profile.template != TemplateKind::Server,
            debug_logs: profile.debug_logs || cli_debug_logs,
            single_file: profile.single_file,
            template: profile.template,
            teleport_mode: profile.teleport_mode,
            places,
            storage_dir,
            config: Mutex::new(config),
            icon_bytes,
            cli_port,
        });
        if generated_now {
            save_config(&rt);
        }
        crate::play::network::set_phase_log_file(rt.debug_logs.then(|| rt.storage_dir.join("standalone.log")));
        if rt.debug_logs {
            // First line of standalone.log: proves Debug logs are
            // on (profile or --debug-logs) and where the file lives,
            // even if nothing else is logged this run.
            crate::play::network::guest_phase_log(&format!(
                "standalone started: {} (place {}, template {:?}, debug logs on)",
                rt.game_name, rt.main_place_id, rt.template
            ));
        }
        *RUNTIME
            .get_or_init(|| RwLock::new(None))
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Some(rt.clone());
        Ok(StandaloneApp::new(rt))
    }

    /// Server-template entry: detect + run on a large-stack thread.
    /// The Windows main thread's default 1 MiB stack overflowed when a
    /// TeleportService attempt nested a second place load + session
    /// start inside the server tick ("thread overflow" crash); Play
    /// normally gets an 8 MiB worker thread (play_worker.rs), a
    /// standalone server ticked on main. The app is constructed on
    /// the thread that runs it because Game is !Send.
    pub fn run_server_on_large_stack(
        payload_file: Option<PathBuf>,
        cli_port: Option<u16>,
        cli_debug_logs: bool,
    ) -> i32 {
        let spawned = std::thread::Builder::new()
            .name("standalone-server".into())
            .stack_size(INSTANCE_STACK)
            .spawn(move || match detect(payload_file, cli_port, cli_debug_logs) {
                Ok(Some(mut app)) => {
                    app.install_crash_handler();
                    app.run_server()
                }
                Ok(None) => {
                    eprintln!("Standalone server: no payload found");
                    1
                }
                Err(e) => {
                    eprintln!("Standalone server: {e}");
                    1
                }
            });
        match spawned {
            Ok(handle) => handle.join().unwrap_or(1),
            Err(e) => {
                eprintln!("Standalone server: could not start server thread: {e}");
                1
            }
        }
    }

    fn save_config(rt: &Runtime) {
        let cfg = rt.config.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Ok(text) = serde_json::to_string_pretty(&cfg) {
            // Read-only tolerant: a DVD standalone keeps running.
            let _ = std::fs::write(rt.storage_dir.join("standalone-config.json"), text);
        }
    }

    // ------------------------------------------------------------ instances

    struct Instance {
        id: u64,
        place_id: u64,
        /// None for the rendered instance (its Game is the app's).
        game: Option<Game>,
        peers: Vec<Peer>,
        /// The local player is in this instance.
        local: bool,
        /// LocalTeleport solo copy (no networking for this place).
        solo_local: bool,
        /// Keep an empty instance alive until this instant: a
        /// teleport destination created for guests who are about to
        /// disconnect and reconnect into it must not unload in the
        /// gap before their fresh join arrives.
        keep_until: Option<Instant>,
    }

    struct Limbo {
        peer: Peer,
        identity: Identity,
        from_place: u64,
    }

    /// Host side: one listener/port, one replication instance per place.
    struct HostManager {
        listener: Listener,
        instances: Vec<Instance>,
        limbo: Vec<Limbo>,
        next_id: u64,
        rendered_id: u64,
        has_local: bool,
        port: u16,
        /// Teleports that move the local player, parked until the
        /// loading screen has been up for the minimum display time.
        /// Instances keep ticking while these wait; guest-only
        /// teleports are never parked here (the guest gates its own
        /// loading screen). (source instance, request, parked at)
        pending_teleports: Vec<(u64, Request, Instant)>,
        /// Accepted links waiting for their hello handshake, which
        /// declares the target place instance to route the join to.
        pending_joins: Vec<(Peer, Instant)>,
        /// Guests told to teleport away whose link is kept open a
        /// grace period so the teleport instruction actually flushes
        /// through the QUIC writer before the connection closes.
        /// Dropping the peer in the same tick only queued the memo
        /// in memory; a host crash/freeze in the destination load
        /// that followed lost it, and the guest saw a bare
        /// disconnect with no Teleporting screen. (peer, queued at)
        closing: Vec<(Peer, Instant, Instant)>,
    }

    /// How often an unacknowledged teleport instruction is resent
    /// on the datagram lane while its link is held open.
    const TELEPORT_RESEND_INTERVAL: Duration = Duration::from_millis(500);
    /// Hard cap for a closing link whose guest never acknowledges
    /// the teleport instruction. Delivery is acknowledged, not
    /// timed: a fixed grace lost the instruction behind replication
    /// backlog when the connection closed.
    const TELEPORT_FLUSH_DEADLINE: Duration = Duration::from_secs(10);

    fn live_ids(rt: &Runtime, place_id: u64) -> Option<(u64, u64)> {
        Some((rt.game_id, place_id))
    }

    /// Stack for instance creation / the server loop. Play normally
    /// runs on an 8 MiB worker thread (play_worker.rs), but a
    /// standalone ticks on the main thread — 1 MiB by default on
    /// Windows — and a teleport nests a whole second place load +
    /// session start inside that tick, which overflowed the server
    /// thread ("thread overflow" on every TeleportService attempt).
    const INSTANCE_STACK: usize = 64 * 1024 * 1024;

    /// Runs `f` on a fresh 64 MiB-stack thread and returns its
    /// result (None when the thread panicked or could not spawn).
    /// Destination place parse + session start recurses far deeper
    /// than a frame thread's stack (1 MiB PE default on Windows);
    /// nesting it in the host/guest frame tick overflowed and
    /// closed the host mid-teleport. The caller blocks meanwhile —
    /// the same stall as creating inline — but on a stack that
    /// cannot overflow, and a panic is contained to the thread.
    fn on_big_stack<T: Send + 'static>(
        name: &str,
        f: impl FnOnce() -> T + Send + 'static,
    ) -> Option<T> {
        let (tx, rx) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name(name.to_string())
            .stack_size(INSTANCE_STACK)
            .spawn(move || {
                let _ = tx.send(f());
            });
        match spawned {
            Ok(handle) => {
                let out = rx.recv().ok();
                // Join before the result is used anywhere: the
                // creating thread must be fully finished (see
                // `SendGame`).
                let _ = handle.join();
                out
            }
            Err(_) => None,
        }
    }

    /// A `Game` created on the big-stack thread, moved back to the
    /// ticking thread. `Game` is `!Send` (its Luau VM holds `Rc`s),
    /// so this is an ownership transfer, not sharing: the creating
    /// thread is joined before the Game is touched again, no other
    /// thread holds a reference into it (pending physics is joined
    /// first), and from then on only the ticking thread uses it —
    /// the same sequential hand-off a Lua state allows. The
    /// alternative (creating nested on the frame thread) overflowed
    /// the Windows main thread and closed the host mid-teleport.
    struct SendGame(Game);
    // SAFETY: see above — exclusive ownership, creating thread
    // joined before first use on the receiving thread.
    unsafe impl Send for SendGame {}

    /// Parses a payload place on a big-stack thread (guest
    /// reconnect / menu / start paths run on the frame thread).
    fn place_document_big_stack(place_id: u64) -> Option<Document> {
        on_big_stack("standalone-place-load", move || place_document(place_id))?
    }

    fn new_instance_game(rt: &Runtime, place_id: u64, host: &mut dyn GameHost, solo: bool) -> Option<Game> {
        // The standalone host is a no-op service host (no plugins);
        // creation uses `()` on the big-stack thread and the Game
        // moves back to the ticking thread, exactly like Play's
        // gameplay worker owns its Game on its own thread.
        let _ = host;
        let ids = live_ids(rt, place_id);
        let created = on_big_stack("standalone-instance", move || {
            let doc = place_document(place_id)?;
            let mut game = Game::new(None);
            game.doc = doc;
            game.show_core_gui = true;
            game.allow_multi_window = false;
            if solo {
                game.start_play(RunMode::Play, &mut (), false, ids);
            } else {
                game.start_play_multi(0, &mut (), false, ids);
            }
            if game.has_pending_play_physics() {
                game.wait_for_play_physics();
            }
            game.is_playing().then_some(SendGame(game))
        })??;
        Some(created.0)
    }

    /// Moves the rendering/input apparatus from the old rendered Game to
    /// the new one when the local player switches place instance.
    fn transfer_render(from: &mut Game, to: &mut Game) {
        to.render_state = from.render_state.take();
        to.renderer = from.renderer.take();
        std::mem::swap(&mut to.scene, &mut from.scene);
        std::mem::swap(&mut to.vf_scene, &mut from.vf_scene);
        std::mem::swap(&mut to.gui, &mut from.gui);
        std::mem::swap(&mut to.meshes, &mut from.meshes);
        std::mem::swap(&mut to.textures, &mut from.textures);
        std::mem::swap(&mut to.effects, &mut from.effects);
        std::mem::swap(&mut to.draw_cache, &mut from.draw_cache);
        std::mem::swap(&mut to.vf_draw_cache, &mut from.vf_draw_cache);
        std::mem::swap(&mut to.assets, &mut from.assets);
        to.viewport_rect = from.viewport_rect;
        to.view_panel = from.view_panel;
        to.show_core_gui = from.show_core_gui;
        to.keep_game_settings = from.keep_game_settings;
        to.fixed_dt = from.fixed_dt;
        to.frame_no = from.frame_no;
        // The transferred scene/renderer/GUI caches are the source
        // place's; the destination session is already running, so
        // force the full unload (terrain/grass/sky/GUIs/sounds)
        // instead of letting old-place decoration leak through.
        // The asset store above stays warm.
        to.reset_place_caches_for_teleport();
    }

    impl HostManager {
        fn instance(&self, id: u64) -> Option<usize> {
            self.instances.iter().position(|i| i.id == id)
        }

        /// Whether the caller-supplied `rendered` Game IS this instance
        /// (Play hosting / a solo local copy: the instance stores no Game
        /// of its own). A server template's main instance also carries
        /// `rendered_id`, but its Game lives in the instance and the
        /// `rendered` argument is a dummy that is not playing: accepting
        /// or ticking through the dummy dropped every joiner and never
        /// stepped the server, so no client could ever join a Server
        /// standalone.
        fn is_rendered(&self, idx: usize) -> bool {
            self.instances[idx].id == self.rendered_id && self.instances[idx].game.is_none()
        }

        fn hosted_place(&self, place_id: u64, exclude: u64) -> Option<u64> {
            self.instances
                .iter()
                .filter(|i| i.place_id == place_id && !i.solo_local && i.id != exclude)
                .map(|i| i.id)
                .max()
        }

        fn create_instance(
            &mut self,
            rt: &Runtime,
            place_id: u64,
            host: &mut dyn GameHost,
            solo: bool,
        ) -> Option<u64> {
            let game = new_instance_game(rt, place_id, host, solo)?;
            let id = self.next_id;
            self.next_id += 1;
            teleport_log(
                rt,
                &format!("instance created on demand: place {place_id} instance {id}"),
            );
            self.instances.push(Instance {
                id,
                place_id,
                game: Some(game),
                peers: Vec::new(),
                local: solo,
                solo_local: false,
                // No idle keep-alive: the join/teleport that asked
                // for this instance puts a player in it this same
                // tick, and once nobody is in it, it unloads like
                // every other empty instance (main included). The
                // reconnect grace in move_all is the only keep.
                keep_until: None,
            });
            Some(id)
        }

        /// Sleep Places off: starts an instance for every bundled
        /// place that has none yet, at server startup. Each creation
        /// runs on the 64 MiB stack thread (`new_instance_game`), one
        /// place at a time, so memory grows by one instance per
        /// place and a place that fails to start is logged and left
        /// to start on demand at its first join instead.
        fn wake_all_places(&mut self, rt: &Runtime, host: &mut dyn GameHost) -> Vec<u64> {
            let mut awake = Vec::new();
            for (place_id, _, _) in &rt.places {
                if self.hosted_place(*place_id, u64::MAX).is_some() {
                    awake.push(*place_id);
                    continue;
                }
                match self.create_instance(rt, *place_id, host, false) {
                    Some(_) => awake.push(*place_id),
                    None => teleport_log(
                        rt,
                        &format!("place {place_id} did not start at server startup; it starts on first join"),
                    ),
                }
            }
            awake
        }

        /// The main-place instance new joiners land in (recreated when it
        /// unloaded while everyone was teleported away).
        fn ensure_main(&mut self, rt: &Runtime, host: &mut dyn GameHost) -> Option<u64> {
            if let Some(id) = self.hosted_place(rt.main_place_id, u64::MAX) {
                return Some(id);
            }
            // The rendered instance may be the main place (Play hosting).
            if let Some(inst) = self.instances.iter().find(|i| i.id == self.rendered_id) {
                if inst.place_id == rt.main_place_id && !inst.solo_local {
                    return Some(inst.id);
                }
            }
            self.create_instance(rt, rt.main_place_id, host, false)
        }

        fn accept_new(&mut self, rt: &Runtime, rendered: &mut Game, host: &mut dyn GameHost) {
            while let Some(link) = self.listener.accept() {
                let peer_addr = link.remote_addr();
                teleport_log(rt, &format!("join connection from {peer_addr}, waiting for hello"));
                self.pending_joins
                    .push((Peer::rejoin(0, PeerLink::Quic(link), None, false), Instant::now()));
            }
            self.poll_pending_joins(rt, rendered, host);
        }

        /// Routes pending joins once their hello arrives: the hello
        /// declares the target place ("take me to that instance"),
        /// so a client teleport reconnect lands directly in the
        /// destination instance as a fresh normal join.
        fn poll_pending_joins(&mut self, rt: &Runtime, rendered: &mut Game, host: &mut dyn GameHost) {
            let mut i = 0;
            while i < self.pending_joins.len() {
                if self.pending_joins[i].1.elapsed() > Duration::from_secs(15) {
                    teleport_log(rt, "pending join dropped (no hello in 15s)");
                    self.pending_joins.remove(i);
                    continue;
                }
                match self.pending_joins[i].0.poll_hello_full() {
                    Ok(Some(hello)) => {
                        let (peer, _) = self.pending_joins.remove(i);
                        if rustudio_engine::standalone::guest_join_blocked(
                            rt.block_user_id_1,
                            false,
                            hello.identity.2,
                        ) {
                            teleport_log(
                                rt,
                                "join blocked: guest declared UserId 1 (Block UserId 1)",
                            );
                            // Dropping the peer closes the connection
                            // before any player/character is created.
                            continue;
                        }
                        let target = if hello.target_place_id == 0 {
                            rt.main_place_id
                        } else {
                            hello.target_place_id
                        };
                        if !place_exists(target) {
                            teleport_log(
                                rt,
                                &format!("join rejected: place {target} is not part of this game"),
                            );
                            let _ = peer.send_teleport(crate::play::network::StandaloneTeleport {
                                place_id: target,
                                source_place_id: hello.source_place_id,
                                data_json: None,
                                reserved: false,
                                load_local: false,
                                failed: Some(format!("place {target} is not part of this game")),
                            });
                            continue;
                        }
                        if hello.source_place_id != 0 || hello.data_json.is_some() {
                            rustudio_engine::play_teleport::set_arrival(Some(Arrival {
                                source_place_id: hello.source_place_id,
                                source_universe_id: rt.game_id,
                                data_json: hello.data_json.clone(),
                                members: None,
                            }));
                        }
                        teleport_log(
                            rt,
                            &format!(
                                "join routing: preparing destination instance for place {target}"
                            ),
                        );
                        let dest = if target == rt.main_place_id {
                            self.ensure_main(rt, host)
                        } else {
                            self.hosted_place(target, u64::MAX)
                                .or_else(|| self.create_instance(rt, target, host, false))
                        };
                        match dest {
                            Some(dest) => {
                                teleport_log(
                                    rt,
                                    &format!(
                                        "join routed to place {target} instance {dest} ({} UserId {})",
                                        hello.identity.0, hello.identity.2
                                    ),
                                );
                                if self
                                    .add_peer_to(dest, rendered, host, peer, Some(hello.identity))
                                    .is_none()
                                {
                                    teleport_log(rt, "join routed but could not add a player slot");
                                }
                            }
                            None => {
                                teleport_log(
                                    rt,
                                    &format!("join dropped: could not start place {target}"),
                                );
                            }
                        }
                    }
                    Ok(None) => i += 1,
                    Err(_) => {
                        self.pending_joins.remove(i);
                    }
                }
            }
        }

        fn poll_limbo(&mut self, rt: &Runtime, rendered: &mut Game, host: &mut dyn GameHost) {
            let mut i = 0;
            while i < self.limbo.len() {
                self.limbo[i].peer.flush_teleport_memo();
                match self.limbo[i].peer.poll_hello() {
                    Ok(Some(identity)) => {
                        let limbo = self.limbo.remove(i);
                        if rustudio_engine::standalone::guest_join_blocked(
                            rt.block_user_id_1,
                            false,
                            identity.2,
                        ) {
                            teleport_log(
                                rt,
                                "rejoin blocked: guest declared UserId 1 (Block UserId 1)",
                            );
                            continue;
                        }
                        // The place it left may have unloaded while
                        // empty; recreate that place on demand for
                        // the return, not the main place.
                        let dest = self
                            .hosted_place(limbo.from_place, u64::MAX)
                            .or_else(|| {
                                (limbo.from_place != 0 && place_exists(limbo.from_place))
                                    .then(|| self.create_instance(rt, limbo.from_place, host, false))
                                    .flatten()
                            })
                            .or_else(|| self.ensure_main(rt, host));
                        if let Some(dest) = dest {
                            self.add_peer_to(dest, rendered, host, limbo.peer, Some(identity));
                        }
                    }
                    Ok(None) => i += 1,
                    Err(_) => {
                        self.limbo.remove(i);
                    }
                }
            }
        }

        /// Adds an existing peer link as a fresh slot in an instance
        /// (teleport rejoin / limbo return). Returns the client_id.
        fn add_peer_to(
            &mut self,
            dest_id: u64,
            rendered: &mut Game,
            host: &mut dyn GameHost,
            peer: Peer,
            identity: Option<Identity>,
        ) -> Option<u64> {
            let idx = self.instance(dest_id)?;
            let link = peer.into_link();
            if self.is_rendered(idx) {
                let slot = rendered.add_play_slot(host, true)?;
                let cid = rendered.play.as_ref()?.client_ids[slot];
                self.instances[idx].peers.push(Peer::rejoin(cid, link, identity, true));
                Some(cid)
            } else {
                let mut game = self.instances[idx].game.take()?;
                let slot = game.add_play_slot(host, true);
                let cid = slot.and_then(|slot| game.play.as_ref().map(|s| s.client_ids[slot]));
                self.instances[idx].game = Some(game);
                let cid = cid?;
                self.instances[idx].peers.push(Peer::rejoin(cid, link, identity, true));
                Some(cid)
            }
        }

        /// Whether a parked local-moving teleport is waiting for the
        /// loading-screen gate.
        fn has_pending_local_teleport(&self) -> bool {
            !self.pending_teleports.is_empty()
        }

        /// Drops parked teleports (leaving): they must not fire while
        /// the session closes.
        fn cancel_pending_teleports(&mut self) {
            if !self.pending_teleports.is_empty() {
                self.pending_teleports.clear();
                rustudio_engine::play_teleport::set_in_flight(false);
            }
        }

        fn is_local_moving(&self, rt: &Runtime, src_id: u64, req: &Request) -> bool {
            self.has_local
                && src_id == self.rendered_id
                && req.user_ids.contains(&(config_identity(rt).2 as u64))
        }

        /// `release_parked`: the app's loading gate is satisfied, so
        /// teleports parked on earlier ticks may proceed now. A
        /// local-moving teleport that arrives this tick is always
        /// parked first, so it gets its own minimum display.
        #[allow(clippy::too_many_arguments)]
        fn tick(
            &mut self,
            rt: &Runtime,
            rendered: &mut Game,
            host: &mut dyn GameHost,
            ctx: &egui::Context,
            dt: f32,
            shift: bool,
            release_parked: bool,
        ) {
            // Join routing creates destination instances for client
            // teleport reconnects nested in this tick; contain any
            // panic there so the host/server stays up.
            // Teleported guests: retry/flush their instruction, then
            // drop the link once the grace period has passed (the
            // guest normally disconnects itself long before).
            self.closing.retain_mut(|(peer, queued_at, last_resend)| {
                let queued = peer.flush_teleport_memo() && peer.teleport_memo_queued();
                let acked = peer.poll_teleport_ack();
                let elapsed = queued_at.elapsed();
                if !acked && last_resend.elapsed() >= TELEPORT_RESEND_INTERVAL {
                    peer.resend_teleport_memo();
                    *last_resend = Instant::now();
                }
                let keep = !acked && elapsed < TELEPORT_FLUSH_DEADLINE;
                if !keep {
                    teleport_log(
                        rt,
                        &format!(
                            "teleport link for peer {} closed after {} ms (instruction queued: {queued}, acknowledged: {acked})",
                            peer.id(),
                            elapsed.as_millis()
                        ),
                    );
                }
                keep
            });
            contain_host_panic(rt, "join routing (client teleport reconnect)", || {
                self.accept_new(rt, rendered, host);
            });
            self.poll_limbo(rt, rendered, host);
            let mut requests: Vec<(u64, Request)> = Vec::new();
            let ids: Vec<u64> = self.instances.iter().map(|i| i.id).collect();
            for id in ids {
                let Some(idx) = self.instance(id) else { continue };
                let solo_local = self.instances[idx].solo_local;
                let mut peers = std::mem::take(&mut self.instances[idx].peers);
                if self.is_rendered(idx) {
                    rendered.pre_capture_focused_client_input(ctx);
                    if solo_local {
                        let step = rendered.play_step(dt);
                        rendered.play_tick(ctx, step, host, true, shift);
                    } else {
                        let _ = tick_host(None, &mut peers, rendered, host, ctx, dt, shift, false);
                    }
                } else if let Some(mut game) = self.instances[idx].game.take() {
                    let _ = tick_host(None, &mut peers, &mut game, host, ctx, dt, shift, false);
                    if let Some(idx2) = self.instance(id) {
                        self.instances[idx2].game = Some(game);
                    }
                }
                // Guest client-side teleport requests ride their peer.
                for peer in peers.iter_mut() {
                    if let Some((place_id, data_json, reserved)) = peer.standalone_teleport.take() {
                        let user_id = peer.standalone_identity.as_ref().map(|i| i.2).unwrap_or(0);
                        requests.push((
                            id,
                            Request {
                                place_id,
                                universe_id: rt.game_id,
                                source_place_id: self.instances[self.instance(id).unwrap_or(0)].place_id,
                                source_universe_id: rt.game_id,
                                data_json,
                                reserved,
                                user_ids: vec![user_id as u64],
                            },
                        ));
                    }
                }
                if let Some(idx2) = self.instance(id) {
                    self.instances[idx2].peers = peers;
                }
                // A server script's TeleportAsync in this instance.
                // While a local teleport is parked, leave further
                // requests queued in the engine: they park behind
                // their own loading display once this one proceeds.
                if self.pending_teleports.is_empty() {
                    // The request slot is process-wide, but several
                    // place instances tick here: only the instance
                    // the request came from (source place, with a
                    // moving peer or the local player in it) may
                    // take it. The first instance ticked used to
                    // consume another instance's teleport and drop
                    // it (no movers there), stranding the guest.
                    if let Some(req) = rustudio_engine::play_teleport::peek_request() {
                        let place_id = self.instances[self.instance(id).unwrap_or(0)].place_id;
                        let mover_here = self.instances[self.instance(id).unwrap_or(0)]
                            .peers
                            .iter()
                            .any(|peer| {
                            peer.standalone_identity
                                .as_ref()
                                .is_some_and(|i| req.user_ids.contains(&(i.2 as u64)))
                            })
                            || self.is_local_moving(rt, id, &req);
                        let belongs = (req.source_place_id == 0
                            || req.source_place_id == place_id)
                            && mover_here;
                        let stale = rustudio_engine::play_teleport::request_age()
                            .is_some_and(|age| age > Duration::from_secs(10));
                        if belongs {
                            if let Some(req) = rustudio_engine::play_teleport::take_request() {
                                rustudio_engine::play_teleport::set_in_flight(true);
                                requests.push((id, req));
                            }
                        } else if stale {
                            rustudio_engine::play_teleport::clear_request();
                            rustudio_engine::play_teleport::set_in_flight(false);
                            teleport_log(
                                rt,
                                &format!(
                                    "dropped stale teleport request to place {} (no owning instance)",
                                    req.place_id
                                ),
                            );
                        }
                    }
                }
            }
            let mut to_process: Vec<(u64, Request)> = Vec::new();
            if release_parked {
                for (src_id, req, parked_at) in self.pending_teleports.drain(..) {
                    teleport_log(
                        rt,
                        &format!(
                            "host local teleport released after {} ms loading (place {})",
                            parked_at.elapsed().as_millis(),
                            req.place_id
                        ),
                    );
                    to_process.push((src_id, req));
                }
            }
            for (src_id, req) in requests {
                if self.is_local_moving(rt, src_id, &req) {
                    teleport_log(
                        rt,
                        &format!(
                            "host local teleport parked for loading screen (place {})",
                            req.place_id
                        ),
                    );
                    self.pending_teleports.push((src_id, req, Instant::now()));
                } else {
                    to_process.push((src_id, req));
                }
            }
            for (src_id, req) in to_process {
                let place_id = req.place_id;
                contain_host_panic(
                    rt,
                    &format!("teleport processing (place {place_id})"),
                    || self.process_teleport(rt, rendered, host, src_id, req),
                );
            }
            rustudio_engine::play_teleport::set_in_flight(!self.pending_teleports.is_empty());
            self.unload_empty(rt, host);
        }

        fn unload_empty(&mut self, rt: &Runtime, host: &mut dyn GameHost) {
            let mut i = 0;
            while i < self.instances.len() {
                let inst = &self.instances[i];
                let clients = inst
                    .game
                    .as_ref()
                    .and_then(|g| g.play.as_ref())
                    .map(|s| s.client_count)
                    .unwrap_or(0);
                // Empty instances unload — the main place too. It
                // does not fire up or stay running with nobody in
                // it; the next join/teleport recreates it on
                // demand. Only the rendered instance (the local
                // player's own Game), a local solo copy, an
                // occupied instance, and a teleport destination
                // inside its reconnect grace stay.
                let unload = instance_should_unload(
                    self.is_rendered(i),
                    inst.local,
                    clients,
                    inst.keep_until.is_some_and(|until| Instant::now() < until),
                    rt.sleep_places,
                );
                if !unload {
                    i += 1;
                } else {
                    let mut inst = self.instances.remove(i);
                    teleport_log(
                        rt,
                        &format!(
                            "instance unloaded: place {} instance {} (empty)",
                            inst.place_id, inst.id
                        ),
                    );
                    if let Some(mut game) = inst.game.take() {
                        game.stop_play(host);
                    }
                }
            }
        }

        fn fail_teleport(&mut self, rendered: &mut Game, src_id: u64, req: &Request, msg: &str) {
            let Some(idx) = self.instance(src_id) else { return };
            for peer in &mut self.instances[idx].peers {
                let uid = peer.standalone_identity.as_ref().map(|i| i.2 as u64);
                if uid.is_some_and(|u| req.user_ids.contains(&u)) {
                    peer.queue_teleport(crate::play::network::StandaloneTeleport {
                        place_id: req.place_id,
                        source_place_id: req.source_place_id,
                        data_json: None,
                        reserved: false,
                        load_local: false,
                        failed: Some(msg.to_string()),
                    });
                }
            }
            rendered.error(format!("Teleport to place {} failed: {msg}", req.place_id));
        }

        /// Moves the local player from the rendered instance to `dest_id`
        /// (an existing hosted instance, or a fresh solo instance when
        /// `dest_id` is None and `solo_place` is set).
        fn move_local(
            &mut self,
            rt: &Runtime,
            rendered: &mut Game,
            host: &mut dyn GameHost,
            req: &Request,
            dest_id: Option<u64>,
            solo_place: Option<u64>,
        ) -> bool {
            let src_id = self.rendered_id;
            let Some(src_idx) = self.instance(src_id) else { return false };
            let src_solo = self.instances[src_idx].solo_local;
            rustudio_engine::play_teleport::set_arrival(Some(Arrival::of(req)));
            // Destination game, ready to become the rendered one.
            let (dest_id, mut dest_game, dest_solo) = match (dest_id, solo_place) {
                (Some(dest_id), _) => {
                    let Some(idx) = self.instance(dest_id) else { return false };
                    let Some(mut game) = self.instances[idx].game.take() else { return false };
                    // Join the existing instance as its local client.
                    let Some(slot) = game.add_play_slot(host, false) else {
                        self.instances[idx].game = Some(game);
                        return false;
                    };
                    if let Some(s) = game.play.as_mut() {
                        s.viewed_client = slot;
                        s.showing = rustudio_engine::runtime::Side::Client;
                    }
                    (dest_id, game, false)
                }
                (None, Some(place_id)) => {
                    let Some(game) = new_instance_game(rt, place_id, host, true) else {
                        return false;
                    };
                    let id = self.next_id;
                    self.next_id += 1;
                    self.instances.push(Instance {
                        id,
                        place_id,
                        game: None,
                        peers: Vec::new(),
                        local: true,
                        solo_local: true,
                        keep_until: None,
                    });
                    (id, game, true)
                }
                (None, None) => return false,
            };
            // Leave the source instance's scene.
            if !src_solo {
                let local_uid = config_identity(rt).2;
                let slot = rendered.play.as_ref().and_then(|s| {
                    s.client_user_ids.iter().position(|&u| u == local_uid)
                });
                if let Some(slot) = slot {
                    rendered.remove_play_client(slot, host);
                }
            }
            std::mem::swap(rendered, &mut dest_game);
            transfer_render(&mut dest_game, rendered);
            // dest_game now holds the old rendered (source) game.
            if src_solo {
                dest_game.stop_play(host);
                if let Some(idx) = self.instance(src_id) {
                    self.instances.remove(idx);
                }
            } else if let Some(idx) = self.instance(src_id) {
                self.instances[idx].game = Some(dest_game);
                self.instances[idx].local = false;
            }
            if let Some(idx) = self.instance(dest_id) {
                self.instances[idx].local = true;
                self.instances[idx].solo_local = dest_solo;
                self.instances[idx].game = None;
            }
            self.rendered_id = dest_id;
            true
        }

        /// Moves one guest peer out of its instance toward `dest_id`:
        /// sends the teleport instruction, then drops the peer; the
        /// guest disconnects and reconnects declaring the destination
        /// place in its hello, joining `dest_id` as a fresh join.
        fn move_peer(
            &mut self,
            rt: &Runtime,
            rendered: &mut Game,
            host: &mut dyn GameHost,
            src_id: u64,
            peer_id: u64,
            dest_id: u64,
            req: &Request,
            load_local: bool,
        ) {
            let Some(src_idx) = self.instance(src_id) else { return };
            let Some(pos) = self.instances[src_idx].peers.iter().position(|p| p.id() == peer_id) else {
                return;
            };
            let mut peer = self.instances[src_idx].peers.remove(pos);
            let identity = peer.standalone_identity.clone();
            let queued = peer.queue_teleport(crate::play::network::StandaloneTeleport {
                place_id: req.place_id,
                source_place_id: req.source_place_id,
                data_json: req.data_json.clone(),
                reserved: req.reserved,
                load_local,
                failed: None,
            });
            // Remove its slot from the source instance: player and
            // character rig leave with it (remove_play_client), so
            // no frozen clone rig stays behind at the teleport
            // brick when the guest later rejoins this place. The
            // rendered Game is only the source when this instance
            // really is the rendered one (Client hosting); a
            // Server main instance also carries `rendered_id` but
            // its Game lives in the instance and `rendered` is a
            // dummy — removing from the dummy removed nothing and
            // left the clone rig/player/slot behind.
            let src_place = self.instances[src_idx].place_id;
            let remove_from = |game: &mut Game, host: &mut dyn GameHost| -> bool {
                let slot = game
                    .play
                    .as_ref()
                    .and_then(|s| s.client_ids.iter().position(|&id| id == peer_id));
                match slot {
                    Some(slot) => game.remove_play_client(slot, host),
                    None => false,
                }
            };
            let cleaned = if self.is_rendered(src_idx) {
                remove_from(rendered, host)
            } else if let Some(idx) = self.instance(src_id) {
                match self.instances[idx].game.take() {
                    Some(mut game) => {
                        let cleaned = remove_from(&mut game, host);
                        if let Some(idx2) = self.instance(src_id) {
                            self.instances[idx2].game = Some(game);
                        }
                        cleaned
                    }
                    None => false,
                }
            } else {
                false
            };
            teleport_log(
                rt,
                &format!(
                    "teleport cleanup: guest peer {peer_id} slot/player/rig {} from place {src_place} instance {src_id}",
                    if cleaned { "removed" } else { "NOT FOUND" }
                ),
            );
            if load_local {
                self.limbo.push(Limbo {
                    peer,
                    identity: identity.unwrap_or_else(|| ("Player".into(), "Player".into(), 0)),
                    from_place: req.source_place_id,
                });
            } else {
                // Client teleport by disconnect/reconnect: the notice
                // above told the guest the destination place; it now
                // disconnects (guaranteeing full unload), shows the
                // Teleporting screen, and reconnects declaring that
                // place in its hello, which routes the fresh join to
                // dest_id's instance. The link is NOT dropped here:
                // queueing only put the memo in the writer task's
                // queue, so the peer is parked in `closing` until
                // the memo has had time to flush and be read (the
                // guest disconnects itself on receipt).
                let _ = (dest_id, identity, queued);
                self.closing.push((peer, Instant::now(), Instant::now()));
            }
        }

        fn process_teleport(
            &mut self,
            rt: &Runtime,
            rendered: &mut Game,
            host: &mut dyn GameHost,
            src_id: u64,
            req: Request,
        ) {
            let Some(src_idx) = self.instance(src_id) else { return };
            let src_place = self.instances[src_idx].place_id;
            let src_solo = self.instances[src_idx].solo_local;
            if !place_exists(req.place_id) {
                self.fail_teleport(
                    rendered,
                    src_id,
                    &req,
                    &format!("place {} is not part of this game", req.place_id),
                );
                return;
            }
            let local_uid = config_identity(rt).2 as u64;
            let local_moving = self.has_local
                && src_id == self.rendered_id
                && req.user_ids.contains(&local_uid);
            // Guest movers: peer ids whose identity is in the request.
            let mut peer_movers: Vec<u64> = self.instances[src_idx]
                .peers
                .iter()
                .filter(|p| {
                    p.standalone_identity
                        .as_ref()
                        .is_some_and(|i| req.user_ids.contains(&(i.2 as u64)))
                })
                .map(|p| p.id())
                .collect();
            let mode = rustudio_engine::standalone::teleport_mode();
            match mode {
                EngineTeleportMode::HostTeleportsAll if self.has_local && !src_solo => {
                    if !local_moving {
                        self.fail_teleport(
                            rendered,
                            src_id,
                            &req,
                            "only the host can teleport in this game",
                        );
                        return;
                    }
                    // Everyone goes with the host.
                    peer_movers = self.instances[src_idx].peers.iter().map(|p| p.id()).collect();
                    self.move_all(rt, rendered, host, src_id, &req, peer_movers, true);
                }
                EngineTeleportMode::LocalTeleport if !src_solo => {
                    for peer_id in peer_movers {
                        self.move_peer(rt, rendered, host, src_id, peer_id, src_id, &req, true);
                    }
                    if local_moving {
                        self.move_local(rt, rendered, host, &req, None, Some(req.place_id));
                    }
                }
                _ => {
                    // MultiInstance (default; server template always), and
                    // returns from a LocalTeleport solo copy.
                    if src_solo {
                        // Back to a hosted instance when the destination
                        // is the main place or already hosted; otherwise
                        // another local place.
                        let hosted = self.hosted_place(req.place_id, src_id);
                        if req.place_id == rt.main_place_id || hosted.is_some() {
                            let dest = match hosted {
                                Some(id) => Some(id),
                                None => self.create_instance(rt, req.place_id, host, false),
                            };
                            if let Some(dest) = dest {
                                self.move_local(rt, rendered, host, &req, Some(dest), None);
                            }
                        } else {
                            self.move_local(rt, rendered, host, &req, None, Some(req.place_id));
                        }
                        return;
                    }
                    self.move_all(rt, rendered, host, src_id, &req, peer_movers, local_moving);
                    let _ = src_place;
                }
            }
        }

        /// MultiInstance move: destination instance is shared by everyone
        /// teleported to that place (a same-place teleport starts a fresh
        /// instance, like a new server).
        fn move_all(
            &mut self,
            rt: &Runtime,
            rendered: &mut Game,
            host: &mut dyn GameHost,
            src_id: u64,
            req: &Request,
            peer_movers: Vec<u64>,
            local_moving: bool,
        ) {
            let src_place = self
                .instance(src_id)
                .map(|idx| self.instances[idx].place_id)
                .unwrap_or(0);
            let existing = if req.place_id == src_place {
                None
            } else {
                self.hosted_place(req.place_id, src_id)
            };
            // Notify every moving guest FIRST, in every case (guest-
            // only, host+party, HostTeleportsAll): the instruction
            // is queued reliably, retried until accepted, and the
            // link is parked open in `closing` so the writer task
            // flushes it before any destination work happens. The
            // guest disconnects itself on receipt, shows
            // Teleporting, and reconnects declaring the target
            // place. Creating the destination before notifying (or
            // dropping the peer in the same tick as queueing) meant
            // a crash/freeze in the nested place load closed the
            // host with the memo still only in memory — the client
            // saw a bare disconnect, no Teleporting screen.
            let guest_movers = !peer_movers.is_empty();
            for peer_id in peer_movers {
                self.move_peer(rt, rendered, host, src_id, peer_id, src_id, req, false);
            }
            if !local_moving {
                // Guest-only: do NOT create the destination here at
                // all. Join routing creates it (on a big-stack
                // thread) when the guest's reconnect hello arrives,
                // so nothing heavy runs between queueing the memo
                // and the guest reading it. An already-hosted
                // destination is kept alive for the reconnect.
                if let Some(id) = existing {
                    if let Some(idx) = self.instance(id) {
                        self.instances[idx].keep_until =
                            Some(Instant::now() + Duration::from_secs(60));
                    }
                }
                teleport_log(
                    rt,
                    &format!(
                        "guest teleport to place {} notified ({} guest(s)); destination {}",
                        req.place_id,
                        if guest_movers { "moving" } else { "none" },
                        if existing.is_some() { "already hosted" } else { "created on reconnect" }
                    ),
                );
                return;
            }
            // The local player moves too: guests are already told;
            // now create/join the destination (creation runs on a
            // 64 MiB thread, never nested on this frame thread).
            let dest_id = match existing {
                Some(id) => id,
                None => {
                    let Some(game) = new_instance_game(rt, req.place_id, host, true) else {
                        teleport_log(
                            rt,
                            &format!(
                                "host teleport to place {} could not start the destination; guests already notified",
                                req.place_id
                            ),
                        );
                        self.fail_teleport(rendered, src_id, req, "could not start the destination place");
                        return;
                    };
                    let id = self.next_id;
                    self.next_id += 1;
                    self.instances.push(Instance {
                        id,
                        place_id: req.place_id,
                        game: Some(game),
                        peers: Vec::new(),
                        local: false,
                        solo_local: false,
                        // The local player swaps into it below;
                        // no idle keep-alive once it empties.
                        keep_until: None,
                    });
                    id
                }
            };
            if existing.is_some() {
                self.move_local(rt, rendered, host, req, Some(dest_id), None);
            } else {
                // Fresh solo instance already holds the local player;
                // swap it into the rendered seat.
                self.swap_rendered_to(rendered, host, dest_id, req);
            }
        }

        /// Makes a freshly created solo instance the rendered one (the
        /// local player already joined it at creation).
        fn swap_rendered_to(
            &mut self,
            rendered: &mut Game,
            host: &mut dyn GameHost,
            dest_id: u64,
            req: &Request,
        ) {
            let src_id = self.rendered_id;
            let Some(idx) = self.instance(dest_id) else { return };
            let Some(mut dest_game) = self.instances[idx].game.take() else { return };
            rustudio_engine::play_teleport::set_arrival(Some(Arrival::of(req)));
            // Leave the source scene.
            let local_uid = local_identity().map(|i| i.2).unwrap_or(0);
            let slot = rendered
                .play
                .as_ref()
                .and_then(|s| s.client_user_ids.iter().position(|&u| u == local_uid));
            if let Some(slot) = slot {
                rendered.remove_play_client(slot, host);
            }
            std::mem::swap(rendered, &mut dest_game);
            transfer_render(&mut dest_game, rendered);
            if let Some(idx) = self.instance(src_id) {
                self.instances[idx].game = Some(dest_game);
                self.instances[idx].local = false;
            }
            if let Some(idx) = self.instance(dest_id) {
                self.instances[idx].local = true;
                self.instances[idx].game = None;
            }
            self.rendered_id = dest_id;
        }

        fn shutdown(&mut self, rendered: &mut Game, host: &mut dyn GameHost) {
            for mut inst in self.instances.drain(..) {
                if let Some(mut game) = inst.game.take() {
                    game.stop_play(host);
                } else if inst.id == self.rendered_id && rendered.is_playing() {
                    rendered.stop_play(host);
                }
            }
            self.limbo.clear();
            self.closing.clear();
        }

        /// Process exit while hosting: every instance closes
        /// gracefully (BindToClose runs, so a final DataStore save
        /// lands) instead of being dropped mid-session.
        fn close_blocking(&mut self, rendered: &mut Game, host: &mut dyn GameHost) {
            for mut inst in self.instances.drain(..) {
                if let Some(mut game) = inst.game.take() {
                    game.close_session_blocking(host);
                } else if inst.id == self.rendered_id && rendered.is_playing() {
                    rendered.close_session_blocking(host);
                }
            }
            self.limbo.clear();
            self.closing.clear();
        }
    }

    // ------------------------------------------------------------ app

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Screen {
        Menu,
        Connect,
        Config,
        InGame,
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Kind {
        None,
        Offline,
        Host,
        Guest,
        GuestLocal,
    }

    /// Which single path a connected guest's teleport notice takes.
    /// Exactly one path ever runs for a move: the guest
    /// disconnect/unload/reconnect path and the host/local
    /// load-in-place path must never both fire.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum GuestTeleportPath {
        /// Disconnect fully, unload, reconnect to the remembered
        /// address declaring the destination place.
        Reconnect,
        /// LocalTeleport mode only: load the place locally, keep
        /// the connection for the return.
        Local,
        Failed,
        /// A guest teleport is already in flight: this notice is a
        /// duplicate/second path and is suppressed.
        Suppress,
    }

    fn guest_teleport_path(
        mode: TeleportMode,
        load_local: bool,
        failed: bool,
        in_flight: bool,
    ) -> GuestTeleportPath {
        if in_flight {
            return GuestTeleportPath::Suppress;
        }
        if failed {
            return GuestTeleportPath::Failed;
        }
        if mode == TeleportMode::LocalTeleport && load_local {
            return GuestTeleportPath::Local;
        }
        // MultiInstance / HostTeleportsAll (and any stray load_local
        // notice outside LocalTeleport mode): reconnect only. The
        // host/local path is suppressed for this move.
        GuestTeleportPath::Reconnect
    }

    /// The exact main-menu bottom text after a kick.
    fn kick_menu_notice(reason: &str) -> String {
        format!("You have been kicked: {reason}")
    }

    /// Only a connected guest auto-leaves on kick. The host and
    /// Play Offline keep the in-place disconnect dialog (the host
    /// is also exempt from force-close), and a GuestLocal solo
    /// copy is a local place like offline: a server kick issued
    /// while it is away lands when it returns to the connection.
    fn guest_kick_auto_leave(kind: Kind, has_kick: bool) -> bool {
        has_kick && kind == Kind::Guest
    }

    /// Whether an instance with nobody in it unloads. The rendered
    /// instance (the local player's own Game) and a local solo
    /// copy stay; every other empty instance unloads, the main
    /// place included — a Server main instance carries its Game
    /// in the instance, so it is not "rendered" and unloads when
    /// its last guest leaves/teleports, then recreates on demand
    /// at the next join/teleport. `keep_until_future` is the
    /// teleport-destination grace while guests reconnect.
    fn instance_should_unload(
        is_rendered: bool,
        local: bool,
        clients: usize,
        keep_until_future: bool,
        sleep_places: bool,
    ) -> bool {
        // Sleep Places off (Server profile): an empty instance never
        // unloads; it stays awake for the next join/teleport.
        sleep_places && !is_rendered && !local && clients == 0 && !keep_until_future
    }

    enum KickStage {
        /// Next frame (Leaving screen already drawn): drop the link.
        Disconnect,
        /// Next frame: unload the session fully, back to the menu.
        Unload,
    }

    struct PendingKick {
        reason: String,
        stage: KickStage,
    }

    enum ReconnectStage {
        /// Next frame (Teleporting screen already drawn): drop the
        /// link, unload the session, then start connecting.
        DisconnectUnload,
        /// Connecting on a worker thread; poll, never block the UI.
        Connecting(std::sync::mpsc::Receiver<Result<Network, String>>),
    }

    struct PendingReconnect {
        place_id: u64,
        source_place_id: u64,
        data_json: Option<String>,
        reserved: bool,
        addr: SocketAddr,
        stage: ReconnectStage,
        deadline: Instant,
    }

    pub struct StandaloneApp {
        rt: Arc<Runtime>,
        screen: Screen,
        kind: Kind,
        manager: Option<HostManager>,
        guest: Option<Network>,
        notice: Option<String>,
        loading: Option<String>,
        connect_host: String,
        connect_port: String,
        cfg_username: String,
        cfg_display: String,
        cfg_user_id: String,
        icon: Option<egui::TextureHandle>,
        icon_tried: bool,
        guest_local_return: u64,
        /// Server address of the current guest connection, kept so a
        /// client teleport can disconnect and reconnect to it
        /// declaring the destination place in the hello.
        guest_addr: Option<SocketAddr>,
        /// Place the guest is currently in (source for teleports).
        guest_place_id: u64,
        /// Loading-screen minimum-display gate (teleports).
        loading_gate: LoadingGate,
        /// A join/teleport is in progress: loading must not clear
        /// until the destination has actually joined.
        join_pending: bool,
        /// The destination join is armed (notice received and old
        /// session dropped, rejoin hello sent, or initial connect):
        /// `game.is_playing()` now means the destination joined, not
        /// the old place still running. This is what the old
        /// clear-if-is_playing check got wrong when it ran before the
        /// teleport notice was drained.
        join_armed: bool,
        /// Guest client-initiated teleport parked until the loading
        /// gate opens, then forwarded to the host.
        parked_guest_request: Option<(u64, Option<String>, bool)>,
        /// Guest LocalTeleport notice parked until the gate opens,
        /// then the place loads locally.
        parked_notice: Option<crate::play::network::StandaloneTeleport>,
        /// GuestLocal return teleport parked until the gate opens,
        /// then the rejoin hello is sent.
        parked_return: Option<Request>,
        /// Host local-moving teleport parked in the manager.
        host_teleport_pending: bool,
        /// Destination place of the guest teleport currently being
        /// handled, if any. Guards mutual exclusion: while set, no
        /// second guest notice, parked request, or host/local
        /// teleport path may fire for another move.
        guest_teleport_in_flight: Option<u64>,
        /// Staged guest disconnect/unload/reconnect in progress.
        pending_reconnect: Option<PendingReconnect>,
        /// Staged guest kick leave in progress (disconnect, then
        /// unload to the menu). Mutually exclusive with every
        /// teleport path: starting it cancels them all.
        pending_kick: Option<PendingKick>,
        /// Leave was chosen in a locally-hosted/offline session: keep
        /// ticking while the session closes gracefully (BindToClose),
        /// then unload to the menu. Guests leave at once (disconnect).
        leaving: bool,
    }

    impl StandaloneApp {
        fn new(rt: Arc<Runtime>) -> Self {
            let cfg = rt.config.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let identity = config_identity(&rt);
            Self {
                connect_host: if cfg.connect_host.is_empty() {
                    "127.0.0.1".into()
                } else {
                    cfg.connect_host.clone()
                },
                connect_port: if cfg.connect_port != 0 {
                    cfg.connect_port.to_string()
                } else {
                    DEFAULT_PORT.to_string()
                },
                cfg_username: identity.0,
                cfg_display: identity.1,
                cfg_user_id: identity.2.to_string(),
                rt,
                screen: Screen::Menu,
                kind: Kind::None,
                manager: None,
                guest: None,
                notice: None,
                loading: None,
                icon: None,
                icon_tried: false,
                guest_local_return: 0,
                guest_addr: None,
                guest_place_id: 0,
                loading_gate: LoadingGate::new(),
                join_pending: false,
                join_armed: false,
                parked_guest_request: None,
                parked_notice: None,
                parked_return: None,
                host_teleport_pending: false,
                guest_teleport_in_flight: None,
                pending_reconnect: None,
                pending_kick: None,
                leaving: false,
            }
        }

        fn phase_log(&self, phase: &str) {
            teleport_log(&self.rt, phase);
        }

        /// Shows (or continues) the loading screen. Teleports pass
        /// `TELEPORT_MIN_LOADING`; joining/leaving pass zero.
        fn show_loading(&mut self, text: &str, min: Duration) {
            self.loading_gate.show(min, Instant::now());
            self.loading = Some(text.to_string());
        }

        fn loading_gate_met(&self) -> bool {
            self.loading_gate.met(Instant::now())
        }

        fn clear_loading(&mut self, why: &str) {
            if self.loading.is_some() {
                self.phase_log(&format!(
                    "loading cleared ({why}, shown {} ms, {} frames)",
                    self.loading_gate.elapsed(Instant::now()).as_millis(),
                    self.loading_gate.frames_drawn
                ));
            }
            self.loading = None;
            self.loading_gate.clear();
            self.join_pending = false;
            self.join_armed = false;
        }

        /// Failure/leave: every parked teleport is dropped.
        fn clear_teleport_pending(&mut self) {
            self.pending_reconnect = None;
            self.pending_kick = None;
            self.guest_teleport_in_flight = None;
            self.parked_guest_request = None;
            self.parked_notice = None;
            self.parked_return = None;
            self.host_teleport_pending = false;
            if let Some(manager) = self.manager.as_mut() {
                manager.cancel_pending_teleports();
            }
            rustudio_engine::play_teleport::set_in_flight(false);
        }

        pub fn is_server_template(&self) -> bool {
            self.rt.template == TemplateKind::Server
        }

        pub fn debug_logs(&self) -> bool {
            self.rt.debug_logs
        }

        /// Installs the crash handler for a standalone: gated by
        /// Debug logs, writing only beside the exe / in app-private
        /// storage — never the shared studio crash directory, so a
        /// standalone crash can never make the studio report
        /// "crashed in the previous session".
        pub fn install_crash_handler(&self) {
            if self.rt.debug_logs {
                rustudio_core::crash::install_to(Some(
                    self.rt.storage_dir.join("standalone.log"),
                ));
            } else {
                rustudio_core::crash::install_to(None);
            }
        }

        pub fn window_title(&self) -> String {
            self.rt.game_name.clone()
        }

        /// The profile icon as a window icon (Linux templates and the
        /// running window on Windows; the exe resource is set at export).
        pub fn window_icon(&self) -> Option<egui::IconData> {
            let bytes = self.rt.icon_bytes.as_ref()?;
            let img = image::load_from_memory(bytes).ok()?.to_rgba8();
            let (width, height) = img.dimensions();
            Some(egui::IconData {
                rgba: img.into_raw(),
                width,
                height,
            })
        }

        fn live_ids(&self, place_id: u64) -> Option<(u64, u64)> {
            live_ids(&self.rt, place_id)
        }

        fn reset_doc(&self, game: &mut Game, place_id: u64) -> bool {
            match place_document_big_stack(place_id) {
                Some(doc) => {
                    game.doc = doc;
                    game.reset_place_caches();
                    game.show_core_gui = true;
                    game.allow_multi_window = false;
                    true
                }
                None => false,
            }
        }

        fn to_menu(&mut self, game: &mut Game, host: &mut dyn GameHost) {
            self.clear_teleport_pending();
            if let Some(mut manager) = self.manager.take() {
                manager.shutdown(game, host);
            }
            self.guest = None;
            self.guest_addr = None;
            self.guest_place_id = 0;
            if game.is_playing() {
                game.stop_play(host);
            }
            rustudio_engine::play_teleport::clear_request();
            rustudio_engine::play_teleport::set_in_flight(false);
            rustudio_engine::play_teleport::set_arrival(None);
            self.kind = Kind::None;
            self.clear_loading("back to menu");
            self.leaving = false;
            self.screen = Screen::Menu;
            self.reset_doc(game, self.rt.main_place_id);
        }

        /// The window is closing. A locally hosted/offline session
        /// closes gracefully (clients leave, BindToClose callbacks
        /// run to their deadline) so settings a script saves on close
        /// actually persist; a guest just disconnects (the server's
        /// BindToClose is the server's business). Menu Leave already
        /// closes this way over frames; this is the exit path, where
        /// no frame follows.
        pub fn on_exit(&mut self, game: &mut Game, host: &mut dyn GameHost) {
            match self.kind {
                Kind::Offline | Kind::Host => {
                    if let Some(mut manager) = self.manager.take() {
                        manager.close_blocking(game, host);
                    }
                    if game.is_playing() {
                        game.close_session_blocking(host);
                    }
                }
                Kind::Guest | Kind::GuestLocal => {
                    if self.screen == Screen::InGame {
                        self.to_menu(game, host);
                    }
                }
                Kind::None => {}
            }
        }

        fn start_offline(&mut self, game: &mut Game, host: &mut dyn GameHost) {
            if !self.reset_doc(game, self.rt.main_place_id) {
                self.notice = Some("Main place is missing from the standalone.".into());
                return;
            }
            rustudio_engine::play_teleport::set_arrival(None);
            game.start_play(RunMode::Play, host, false, self.live_ids(self.rt.main_place_id));
            if game.is_playing() {
                self.kind = Kind::Offline;
                self.screen = Screen::InGame;
                self.notice = None;
            } else {
                self.notice = Some("Could not start the game.".into());
            }
        }

        fn start_host(&mut self, game: &mut Game, host: &mut dyn GameHost) {
            let want_port = self
                .rt
                .cli_port
                .or_else(|| {
                    let cfg = self.rt.config.lock().unwrap_or_else(|e| e.into_inner());
                    (cfg.port != 0).then_some(cfg.port)
                })
                .unwrap_or(DEFAULT_PORT);
            let key = bearer_key(&self.rt);
            let listener = Listener::bind_standalone(
                SocketAddr::from(([0, 0, 0, 0], want_port)),
                key,
            )
            .or_else(|_| Listener::bind_standalone(SocketAddr::from(([0, 0, 0, 0], 0)), key));
            let listener = match listener {
                Ok(l) => l,
                Err(e) => {
                    self.notice = Some(format!("Could not host: {e}"));
                    return;
                }
            };
            let port = listener.addr().port();
            if !self.reset_doc(game, self.rt.main_place_id) {
                self.notice = Some("Main place is missing from the standalone.".into());
                return;
            }
            rustudio_engine::play_teleport::set_arrival(None);
            game.start_play(RunMode::Play, host, false, self.live_ids(self.rt.main_place_id));
            if !game.is_playing() {
                self.notice = Some("Could not start the game.".into());
                return;
            }
            self.manager = Some(HostManager {
                listener,
                instances: vec![Instance {
                    id: 1,
                    place_id: self.rt.main_place_id,
                    game: None,
                    peers: Vec::new(),
                    local: true,
                    solo_local: false,
                    keep_until: None,
                }],
                limbo: Vec::new(),
                next_id: 2,
                rendered_id: 1,
                has_local: true,
                port,
                pending_teleports: Vec::new(),
                pending_joins: Vec::new(),
                closing: Vec::new(),
            });
            self.kind = Kind::Host;
            self.screen = Screen::InGame;
            self.notice = Some(format!(
                "Hosting on port {port}. Friends join with Connect: your IP, port {port}."
            ));
            game.info(format!("Standalone server listening on port {port} (UDP)"));
        }

        fn start_connect(&mut self, game: &mut Game, host: &mut dyn GameHost) {
            let host_text = self.connect_host.trim().to_string();
            let port: u16 = self.connect_port.trim().parse().unwrap_or(DEFAULT_PORT);
            let addr: SocketAddr = match format!("{host_text}:{port}").parse() {
                Ok(a) => a,
                Err(_) => {
                    // Hostname: resolve once.
                    match std::net::ToSocketAddrs::to_socket_addrs(&(host_text.as_str(), port))
                        .ok()
                        .and_then(|mut it| it.next())
                    {
                        Some(a) => a,
                        None => {
                            self.notice = Some(format!("Could not resolve {host_text}:{port}"));
                            return;
                        }
                    }
                }
            };
            {
                let mut cfg = self.rt.config.lock().unwrap_or_else(|e| e.into_inner());
                cfg.connect_host = host_text;
                cfg.connect_port = port;
            }
            save_config(&self.rt);
            let identity = config_identity(&self.rt);
            match Network::connect_standalone(addr, bearer_key(&self.rt), identity) {
                Ok(network) => {
                    self.reset_doc(game, self.rt.main_place_id);
                    self.guest_addr = Some(addr);
                    self.guest_place_id = self.rt.main_place_id;
                    self.guest = Some(network);
                    self.kind = Kind::Guest;
                    self.screen = Screen::InGame;
                    self.show_loading(&format!("Joining {addr}"), Duration::ZERO);
                    self.join_pending = true;
                    self.join_armed = true;
                    self.notice = None;
                    let _ = host;
                }
                Err(e) => {
                    self.notice = Some(format!("Could not connect to {addr}: {e}"));
                }
            }
        }

        fn leave_requested(game: &Game) -> bool {
            // Native menu Leave (leave_request, any slot) AND the
            // CoreScripts LeaveGame path (game:Shutdown() ->
            // shutdown_requested). Checking only the active slot's
            // leave_request missed the latter: play_tick stopped the
            // session and the edit document stayed on screen.
            game.leave_or_shutdown_requested()
        }

        /// One frame: menu, or the running session + viewport.
        pub fn frame(
            &mut self,
            game: &mut Game,
            host: &mut dyn GameHost,
            ui: &mut egui::Ui,
            dt: f32,
            shift: bool,
        ) {
            let ctx = ui.ctx().clone();
            match self.screen {
                Screen::Menu | Screen::Connect | Screen::Config => {
                    self.menu_frame(game, host, ui);
                }
                Screen::InGame => {
                    self.game_frame(game, host, &ctx, dt, shift);
                    if self.screen != Screen::InGame {
                        self.menu_frame(game, host, ui);
                        return;
                    }
                    if self.loading.is_none()
                        && rustudio_engine::play_teleport::in_flight()
                    {
                        // Offline/local teleport waiting out its
                        // 500 ms in poll_teleport: same loading
                        // screen, gate starts now.
                        self.show_loading("Teleporting", TELEPORT_MIN_LOADING);
                    }
                    if self.loading.is_some()
                        || rustudio_engine::play_teleport::in_flight()
                    {
                        // Loading/teleporting: the overlay covers the
                        // screen, so rendering the old place's viewport
                        // underneath only burns CPU/GPU (fans ramping,
                        // client appearing frozen) and starves the
                        // guest tick that drains the join snapshot.
                        self.loading_overlay(ui);
                    } else {
                        egui::CentralPanel::default()
                            .frame(egui::Frame::new().fill(egui::Color32::BLACK))
                            .show(ui, |ui| {
                                game.player_viewport(ui, rustudio_core::time::Instant::now());
                            });
                    }
                }
            }
        }

        fn game_frame(
            &mut self,
            game: &mut Game,
            host: &mut dyn GameHost,
            ctx: &egui::Context,
            dt: f32,
            shift: bool,
        ) {
            // Leave, chosen in the in-game menu last frame. A guest
            // disconnects and unloads at once (the server's BindToClose
            // is the server's business, not the leaving client's). A
            // locally hosted/offline session closes gracefully: keep
            // ticking below while play_tick runs the close (clients
            // leave, server BindToClose callbacks run to their deadline),
            // then unload to the main menu once the session has ended —
            // never leave the stopped session's edit document on screen.
            // A kicked connected guest leaves automatically, staged
            // like the teleport teardown. This runs before Leave,
            // session-end, and every teleport path: the kick wins
            // and no teleport for the same move may also fire.
            if self.pending_kick.is_some() {
                self.advance_pending_kick(game, host);
                return;
            }
            if let Some(reason) = self.take_guest_kick(game) {
                self.start_kick_leave(reason);
                return;
            }
            if self.leaving {
                if !game.is_playing() {
                    self.to_menu(game, host);
                    return;
                }
            } else if Self::leave_requested(game) {
                match self.kind {
                    Kind::Guest | Kind::GuestLocal => {
                        if self.rt.debug_logs {
                            eprintln!("Leaving the server");
                        }
                        self.to_menu(game, host);
                        return;
                    }
                    Kind::Offline | Kind::Host => {
                        // Leaving clears any parked teleport: it must
                        // not fire while the session closes.
                        self.clear_teleport_pending();
                        self.leaving = true;
                        self.show_loading("Leaving", Duration::ZERO);
                    }
                    Kind::None => {}
                }
            } else if self.kind != Kind::None
                && !game.is_playing()
                && self.loading.is_none()
            {
                // The session ended under us (shutdown/leave step, a
                // script's game:Shutdown()): unload to the menu instead
                // of showing the stopped playtest's document. (A guest
                // still joining/teleporting has `loading` set.)
                self.to_menu(game, host);
                return;
            }
            if self.pending_reconnect.is_some() {
                // Staged guest teleport: Teleporting screen is up;
                // disconnect/unload/connect without ever blocking
                // the frame loop on the old session or the network.
                self.advance_pending_reconnect(game, host);
                return;
            }
            match self.kind {
                Kind::Offline => {
                    let step = game.play_step(dt);
                    game.pre_capture_focused_client_input(ctx);
                    game.play_tick(ctx, step, host, true, shift);
                    if !self.leaving && game.poll_teleport() {
                        // poll_teleport already waited 500 ms with the
                        // loading screen up (in_flight), past the 300 ms
                        // minimum; the destination starts now.
                        self.show_loading("Teleporting", TELEPORT_MIN_LOADING);
                        game.stop_play(host);
                        game.start_play(RunMode::Play, host, false, None);
                        rustudio_engine::play_teleport::set_in_flight(false);
                        self.clear_loading("offline teleport destination started");
                    } else {
                        self.clear_stale_teleport_loading();
                    }
                }
                Kind::Host => {
                    let release = self.host_teleport_pending && self.loading_gate_met();
                    if let Some(manager) = self.manager.as_mut() {
                        manager.tick(&self.rt, game, host, ctx, dt, shift, release);
                    }
                    let parked = self
                        .manager
                        .as_ref()
                        .is_some_and(|m| m.has_pending_local_teleport());
                    if parked {
                        if !self.host_teleport_pending {
                            self.phase_log("host local teleport loading screen up");
                        }
                        self.host_teleport_pending = true;
                        self.show_loading("Teleporting", TELEPORT_MIN_LOADING);
                    } else if self.host_teleport_pending && release {
                        // Released and processed this tick (moved, or
                        // failed in place): the minimum display was
                        // already satisfied before it proceeded.
                        self.host_teleport_pending = false;
                        rustudio_engine::play_teleport::set_in_flight(false);
                        self.clear_loading("host local teleport processed");
                    }
                    game.drain_play_clients_for_render(None);
                }
                Kind::Guest => {
                    // A parked LocalTeleport notice loads once the
                    // loading gate opens.
                    if self.parked_notice.is_some() && self.loading_gate_met() {
                        let tp = self.parked_notice.take().expect("parked notice");
                        self.execute_local_teleport(game, host, tp);
                        // Now GuestLocal (or back at the menu): the
                        // network guest must not tick against the
                        // local session this frame.
                        return;
                    }
                    // Client-side teleports: park the request behind
                    // the loading screen first, forward it to the host
                    // only once the minimum display has passed.
                    if self.parked_guest_request.is_some() {
                        if self.loading_gate_met() {
                            let (place_id, data_json, reserved) =
                                self.parked_guest_request.take().expect("parked request");
                            self.phase_log(&format!(
                                "guest teleport request released after loading (place {place_id})"
                            ));
                            if self.rt.teleport_mode == TeleportMode::MultiInstance {
                                // Client-only teleport: disconnect and
                                // reconnect declaring the destination
                                // place; no in-connection migration.
                                let source = self.guest_place_id;
                                self.reconnect_to_place(
                                    game,
                                    host,
                                    place_id,
                                    source,
                                    data_json,
                                    reserved,
                                );
                                return;
                            }
                            if let Some(guest) = self.guest.as_mut() {
                                let _ = guest.standalone_teleport_request(
                                    place_id,
                                    data_json,
                                    reserved,
                                );
                            }
                        }
                    } else if !self.join_pending {
                        if let Some(req) = rustudio_engine::play_teleport::peek_request() {
                            rustudio_engine::play_teleport::take_request();
                            rustudio_engine::play_teleport::set_in_flight(true);
                            self.show_loading("Teleporting", TELEPORT_MIN_LOADING);
                            self.join_pending = true;
                            self.join_armed = false;
                            self.phase_log(&format!(
                                "guest teleport request parked for loading screen (place {})",
                                req.place_id
                            ));
                            self.parked_guest_request =
                                Some((req.place_id, req.data_json.clone(), req.reserved));
                        }
                    }
                    let step = game.play_step(dt);
                    let result = self
                        .guest
                        .as_mut()
                        .map(|guest| guest.tick(game, host, ctx, step, shift));
                    match result {
                        Some(Err(e)) => {
                            // A kick delivered in the same tick the
                            // link dropped supersedes both the
                            // disconnect and any teleport notice.
                            if let Some(reason) = self.take_guest_kick(game) {
                                self.start_kick_leave(reason);
                                return;
                            }
                            // A teleport notice delivered in the same
                            // tick the link dropped supersedes the
                            // disconnect: it IS the teleport.
                            if let Some(tp) =
                                self.guest.as_mut().and_then(|g| g.take_teleport_notice())
                            {
                                self.on_guest_teleport(game, host, tp);
                                if self.screen != Screen::InGame {
                                    return;
                                }
                            } else {
                                self.phase_log(&format!(
                                    "guest disconnected (place {}): {e}",
                                    self.guest_place_id
                                ));
                                self.notice = Some(format!("Disconnected: {e}"));
                                self.to_menu(game, host);
                                return;
                            }
                        }
                        _ => {}
                    }
                    // A kick delivered this tick leaves at once,
                    // before any teleport notice for the same move.
                    if let Some(reason) = self.take_guest_kick(game) {
                        self.start_kick_leave(reason);
                        return;
                    }
                    // Drain the teleport notice BEFORE any loading-clear
                    // check: the old order cleared loading because the
                    // old place was still playing, in the same frame the
                    // notice arrived.
                    if let Some(tp) = self.guest.as_mut().and_then(|g| g.take_teleport_notice()) {
                        self.on_guest_teleport(game, host, tp);
                        if self.screen != Screen::InGame {
                            return;
                        }
                    }
                    if self.loading.is_some()
                        && self.join_pending
                        && self.join_armed
                        && game.is_playing()
                        && self.loading_gate_met()
                    {
                        // Destination joined and the minimum display
                        // has passed: only now may loading clear.
                        rustudio_engine::play_teleport::set_in_flight(false);
                        if self.guest_teleport_in_flight.take().is_some() {
                            self.phase_log("guest teleport complete: joined destination");
                        }
                        self.clear_loading("destination joined");
                    }
                    game.drain_play_clients_for_render(None);
                }
                Kind::GuestLocal => {
                    // Teleport back to the hosted place: park behind
                    // the loading screen, then rejoin over the
                    // still-open connection instead of loading locally.
                    if self.parked_return.is_some() && self.loading_gate_met() {
                        let req = self.parked_return.take().expect("parked return");
                        let source = self.guest_local_return;
                        self.reconnect_to_place(
                            game,
                            host,
                            req.place_id,
                            source,
                            req.data_json.clone(),
                            req.reserved,
                        );
                        return;
                    }
                    if self.parked_return.is_none() {
                        if let Some(req) = rustudio_engine::play_teleport::peek_request() {
                            if req.place_id == self.guest_local_return
                                || req.place_id == self.rt.main_place_id
                            {
                                rustudio_engine::play_teleport::take_request();
                                rustudio_engine::play_teleport::set_in_flight(true);
                                self.show_loading("Teleporting", TELEPORT_MIN_LOADING);
                                self.join_pending = true;
                                self.join_armed = false;
                                self.phase_log(&format!(
                                    "guest local return parked for loading screen (place {})",
                                    req.place_id
                                ));
                                self.parked_return = Some(req);
                            }
                        }
                    }
                    let step = game.play_step(dt);
                    game.pre_capture_focused_client_input(ctx);
                    game.play_tick(ctx, step, host, true, shift);
                    if self.parked_return.is_none() && game.poll_teleport() {
                        self.show_loading("Teleporting", TELEPORT_MIN_LOADING);
                        game.stop_play(host);
                        game.start_play(RunMode::Play, host, false, None);
                        rustudio_engine::play_teleport::set_in_flight(false);
                        self.clear_loading("local teleport destination started");
                    } else {
                        self.clear_stale_teleport_loading();
                    }
                }
                Kind::None => {
                    self.screen = Screen::Menu;
                }
            }
            // The graceful close finished during this tick.
            if self.leaving && !game.is_playing() {
                self.to_menu(game, host);
            }
        }

        /// Offline/local teleport failed inside `poll_teleport`
        /// (in_flight dropped, no destination): the loading screen
        /// that `frame` raised for it comes down.
        fn clear_stale_teleport_loading(&mut self) {
            if self.loading.as_deref() == Some("Teleporting")
                && !self.join_pending
                && !rustudio_engine::play_teleport::in_flight()
            {
                self.clear_loading("teleport failed or finished");
            }
        }

        /// A kick reason waiting for this connected guest, if any:
        /// the host's kick instruction, or a kick the guest's own
        /// session already recorded (a client-side Kick, or one
        /// that rode the join snapshot into the dialog state).
        fn take_guest_kick(&mut self, game: &Game) -> Option<String> {
            if !guest_kick_auto_leave(self.kind, true) {
                return None;
            }
            if let Some(reason) = self.guest.as_mut().and_then(|g| g.take_kick_notice()) {
                return Some(reason);
            }
            game.play.as_ref().and_then(|s| s.game.kicked.clone())
        }

        /// Connected guest kicked: leave automatically, staged
        /// across frames like the teleport teardown so the UI
        /// never freezes (Leaving screen first, then disconnect,
        /// then full unload to the main menu). Every teleport
        /// path is cancelled first — a kick and a teleport for
        /// the same move never both run; the kick wins.
        fn start_kick_leave(&mut self, reason: String) {
            let suppressed_teleport = self.guest_teleport_in_flight.is_some()
                || self.pending_reconnect.is_some()
                || self.parked_guest_request.is_some()
                || self.parked_notice.is_some()
                || self.parked_return.is_some();
            self.clear_teleport_pending();
            if let Some(guest) = self.guest.as_mut() {
                // A queued teleport notice for this move is dropped.
                let _ = guest.take_teleport_notice();
            }
            rustudio_engine::play_teleport::clear_request();
            self.leaving = false;
            self.show_loading("Leaving", Duration::ZERO);
            self.phase_log(&format!(
                "kick: leaving to main menu (reason: {reason}){}",
                if suppressed_teleport {
                    "; teleport path suppressed for this move"
                } else {
                    ""
                }
            ));
            self.pending_kick = Some(PendingKick {
                reason,
                stage: KickStage::Disconnect,
            });
        }

        /// One staged step of a guest kick leave per frame.
        fn advance_pending_kick(&mut self, game: &mut Game, host: &mut dyn GameHost) {
            let Some(pending) = self.pending_kick.take() else {
                return;
            };
            match pending.stage {
                KickStage::Disconnect => {
                    self.phase_log("kick: disconnecting fully");
                    // Disconnect first, like Leaving: dropping the
                    // guest link closes the connection.
                    self.guest = None;
                    self.phase_log("kick: disconnected");
                    self.pending_kick = Some(PendingKick {
                        reason: pending.reason,
                        stage: KickStage::Unload,
                    });
                }
                KickStage::Unload => {
                    self.phase_log("kick: unloading session");
                    if game.is_playing() {
                        let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            game.stop_play_now(host);
                        }));
                        if stopped.is_err() {
                            self.phase_log(
                                "kick: unload panicked; returning to menu instead of freezing",
                            );
                        }
                    }
                    game.reset_place_caches_for_teleport();
                    // Fully back to the standalone main menu, same
                    // as Leaving, with the exact bottom text.
                    self.to_menu(game, host);
                    self.notice = Some(kick_menu_notice(&pending.reason));
                    self.phase_log(&format!(
                        "kick: back at main menu: {}",
                        kick_menu_notice(&pending.reason)
                    ));
                }
            }
        }

        /// Client teleport by full disconnect/reconnect, staged
        /// across frames so the UI never freezes: this call only
        /// raises the Teleporting screen and arms the state machine
        /// (exactly one guest teleport in flight — a second call is
        /// suppressed). Later frames drop the link fully (like
        /// leaving), unload the old place, and reconnect on a
        /// worker thread to the remembered address declaring the
        /// destination place in the hello. Failure returns to the
        /// menu with a message, never a freeze.
        fn reconnect_to_place(
            &mut self,
            game: &mut Game,
            host: &mut dyn GameHost,
            place_id: u64,
            source_place_id: u64,
            data_json: Option<String>,
            reserved: bool,
        ) {
            if let Some(in_flight) = self.guest_teleport_in_flight {
                self.phase_log(&format!(
                    "guest teleport to place {place_id} suppressed: teleport to place {in_flight} already in flight (exactly one path runs)"
                ));
                return;
            }
            self.show_loading("Teleporting", TELEPORT_MIN_LOADING);
            rustudio_engine::play_teleport::set_in_flight(true);
            self.join_pending = true;
            self.join_armed = false;
            let Some(addr) = self.guest_addr else {
                self.notice = Some("Teleport failed: no server connection to reconnect to.".into());
                self.to_menu(game, host);
                return;
            };
            self.guest_teleport_in_flight = Some(place_id);
            self.phase_log(&format!(
                "guest teleport path: disconnect/unload/reconnect (place {source_place_id} -> {place_id} via {addr}); host/local teleport path suppressed for this move"
            ));
            self.pending_reconnect = Some(PendingReconnect {
                place_id,
                source_place_id,
                data_json,
                reserved,
                addr,
                stage: ReconnectStage::DisconnectUnload,
                deadline: Instant::now() + Duration::from_secs(30),
            });
        }

        /// One staged step of a guest disconnect/reconnect per frame.
        fn advance_pending_reconnect(&mut self, game: &mut Game, host: &mut dyn GameHost) {
            let Some(mut pending) = self.pending_reconnect.take() else {
                return;
            };
            match pending.stage {
                ReconnectStage::DisconnectUnload => {
                    self.phase_log(&format!(
                        "guest teleport: disconnecting fully from {} (place {})",
                        pending.addr, pending.source_place_id
                    ));
                    // Disconnect first, like leaving: dropping the
                    // guest link closes the connection; nothing of
                    // the old session stays connected.
                    self.guest = None;
                    self.phase_log("guest teleport: disconnected");
                    if game.is_playing() {
                        let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            game.stop_play_now(host);
                        }));
                        if stopped.is_err() {
                            self.phase_log(
                                "guest teleport: unload panicked; returning to menu instead of freezing",
                            );
                            self.notice =
                                Some("Teleport failed: could not unload the previous place.".into());
                            self.to_menu(game, host);
                            return;
                        }
                    }
                    game.reset_place_caches_for_teleport();
                    rustudio_engine::play_teleport::set_arrival(Some(Arrival {
                        source_place_id: pending.source_place_id,
                        source_universe_id: self.rt.game_id,
                        data_json: pending.data_json.clone(),
                        members: None,
                    }));
                    if !self.reset_doc(game, pending.place_id) {
                        self.notice =
                            Some(format!("Place {} is missing from the standalone.", pending.place_id));
                        self.to_menu(game, host);
                        return;
                    }
                    self.phase_log(&format!(
                        "guest teleport: unloaded; reconnecting to {} declaring place {}",
                        pending.addr, pending.place_id
                    ));
                    let addr = pending.addr;
                    let key = bearer_key(&self.rt);
                    let identity = config_identity(&self.rt);
                    let (place_id, source, data_json, reserved) = (
                        pending.place_id,
                        pending.source_place_id,
                        pending.data_json.clone(),
                        pending.reserved,
                    );
                    let (tx, rx) = std::sync::mpsc::channel();
                    let spawned = std::thread::Builder::new()
                        .name("guest-teleport-reconnect".into())
                        .spawn(move || {
                            let result = Network::connect_standalone_to(
                                addr, key, identity, place_id, source, data_json, reserved,
                            );
                            let _ = tx.send(result);
                        });
                    match spawned {
                        Ok(_) => {
                            pending.stage = ReconnectStage::Connecting(rx);
                            pending.deadline = Instant::now() + Duration::from_secs(20);
                            self.pending_reconnect = Some(pending);
                        }
                        Err(e) => {
                            self.notice =
                                Some(format!("Teleport failed: could not reconnect to {addr}: {e}"));
                            self.to_menu(game, host);
                        }
                    }
                }
                ReconnectStage::Connecting(rx) => match rx.try_recv() {
                    Ok(Ok(network)) => {
                        self.guest = Some(network);
                        self.guest_place_id = pending.place_id;
                        self.kind = Kind::Guest;
                        self.screen = Screen::InGame;
                        self.join_armed = true;
                        self.phase_log(&format!(
                            "guest teleport: reconnected to {}, hello sent declaring place {}; waiting for destination join",
                            pending.addr, pending.place_id
                        ));
                    }
                    Ok(Err(e)) => {
                        self.notice = Some(format!(
                            "Teleport failed: could not reconnect to {}: {e}",
                            pending.addr
                        ));
                        self.to_menu(game, host);
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => {
                        if Instant::now() >= pending.deadline {
                            self.phase_log(&format!(
                                "guest teleport: reconnect to {} timed out; returning to menu",
                                pending.addr
                            ));
                            self.notice = Some(format!(
                                "Teleport failed: reconnect to {} timed out.",
                                pending.addr
                            ));
                            self.to_menu(game, host);
                        } else {
                            pending.stage = ReconnectStage::Connecting(rx);
                            self.pending_reconnect = Some(pending);
                        }
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        self.notice = Some(format!(
                            "Teleport failed: could not reconnect to {}.",
                            pending.addr
                        ));
                        self.to_menu(game, host);
                    }
                },
            }
        }

        fn on_guest_teleport(
            &mut self,
            game: &mut Game,
            host: &mut dyn GameHost,
            tp: crate::play::network::StandaloneTeleport,
        ) {
            self.phase_log(&format!(
                "teleport notice received (place {}, load_local {}, failed {})",
                tp.place_id,
                tp.load_local,
                tp.failed.is_some()
            ));
            let path = guest_teleport_path(
                self.rt.teleport_mode,
                tp.load_local,
                tp.failed.is_some(),
                self.guest_teleport_in_flight.is_some(),
            );
            if path == GuestTeleportPath::Suppress {
                self.phase_log(&format!(
                    "guest teleport notice to place {} suppressed: another guest teleport is already in flight; exactly one path runs",
                    tp.place_id
                ));
                return;
            }
            // Exactly one path: every other parked/host/local route
            // for this move is cancelled before the chosen path runs.
            let mut suppressed: Vec<&str> = Vec::new();
            if self.parked_guest_request.take().is_some() {
                suppressed.push("parked guest request");
            }
            if self.parked_notice.take().is_some() {
                suppressed.push("parked local notice");
            }
            if self.parked_return.take().is_some() {
                suppressed.push("parked local return");
            }
            if rustudio_engine::play_teleport::peek_request().is_some() {
                rustudio_engine::play_teleport::clear_request();
                suppressed.push("local teleport request");
            }
            if let Some(manager) = self.manager.as_mut() {
                if manager.has_pending_local_teleport() {
                    manager.cancel_pending_teleports();
                    suppressed.push("host local teleport");
                }
            }
            if !suppressed.is_empty() {
                self.phase_log(&format!(
                    "guest teleport: suppressed other path(s) for this move: {}",
                    suppressed.join(", ")
                ));
            }
            match path {
                GuestTeleportPath::Suppress => unreachable!(),
                GuestTeleportPath::Failed => {
                    let msg = tp.failed.clone().unwrap_or_default();
                    self.clear_teleport_pending();
                    self.clear_loading("teleport failed");
                    self.notice = Some(format!("Teleport failed: {msg}"));
                    game.error(format!("TeleportInitFailed: {msg}"));
                }
                GuestTeleportPath::Local => {
                    self.phase_log(&format!(
                        "guest teleport path: local load (LocalTeleport mode, place {}); disconnect/reconnect path suppressed for this move",
                        tp.place_id
                    ));
                    self.guest_teleport_in_flight = Some(tp.place_id);
                    self.show_loading("Teleporting", TELEPORT_MIN_LOADING);
                    self.join_pending = true;
                    self.join_armed = false;
                    self.parked_notice = Some(tp);
                }
                GuestTeleportPath::Reconnect => {
                    if tp.load_local {
                        self.phase_log(
                            "guest teleport: load_local notice outside LocalTeleport mode; host/local path suppressed, using disconnect/reconnect",
                        );
                    }
                    let source = if tp.source_place_id != 0 {
                        tp.source_place_id
                    } else {
                        self.guest_place_id
                    };
                    self.reconnect_to_place(
                        game,
                        host,
                        tp.place_id,
                        source,
                        tp.data_json.clone(),
                        tp.reserved,
                    );
                }
            }
        }


        /// LocalTeleport: load the place locally; the connection
        /// stays open in limbo for the return. Runs only after the
        /// loading gate opened.
        fn execute_local_teleport(
            &mut self,
            game: &mut Game,
            host: &mut dyn GameHost,
            tp: crate::play::network::StandaloneTeleport,
        ) {
            self.guest_local_return = tp.source_place_id;
            if game.is_playing() {
                game.stop_play(host);
            }
            rustudio_engine::play_teleport::set_arrival(Some(Arrival {
                source_place_id: tp.source_place_id,
                source_universe_id: self.rt.game_id,
                data_json: tp.data_json.clone(),
                members: None,
            }));
            if self.reset_doc(game, tp.place_id) {
                game.start_play(RunMode::Play, host, false, self.live_ids(tp.place_id));
                self.kind = Kind::GuestLocal;
                rustudio_engine::play_teleport::set_in_flight(false);
                self.guest_teleport_in_flight = None;
                self.clear_loading("local teleport place loaded");
                self.phase_log(&format!("local teleport place {} loaded", tp.place_id));
            } else {
                self.notice = Some(format!("Place {} is missing from the standalone.", tp.place_id));
                self.to_menu(game, host);
            }
        }

        fn icon_texture(&mut self, ctx: &egui::Context) -> Option<egui::TextureHandle> {
            if !self.icon_tried {
                self.icon_tried = true;
                if let Some(bytes) = &self.rt.icon_bytes {
                    if let Ok(img) = image::load_from_memory(bytes) {
                        let rgba = img.to_rgba8();
                        let size = [rgba.width() as usize, rgba.height() as usize];
                        let color = egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
                        self.icon = Some(ctx.load_texture("standalone-icon", color, egui::TextureOptions::LINEAR));
                    }
                }
            }
            self.icon.clone()
        }

        /// The shared game logo: icon (or the game's initial) in
        /// tilted overlapping square frames, game name large, creator
        /// under it. Menu and loading screen draw exactly this.
        /// Returns the y of the game name.
        fn draw_logo(&mut self, ui: &egui::Ui, rect: egui::Rect) -> f32 {
            let ctx = ui.ctx().clone();
            let painter = ui.painter().clone();
            let cx = rect.center().x;
            let icon_size = 150.0_f32.min(rect.height() * 0.24);
            let icon_center = egui::pos2(cx, rect.top() + rect.height() * 0.20);
            // Tilted overlapping square frames behind the icon.
            for (angle, alpha) in [(-0.10_f32, 70u8), (0.07, 110), (0.0, 200)] {
                let half = icon_size * 0.58;
                let corners: Vec<egui::Pos2> = [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)]
                    .iter()
                    .map(|(x, y)| {
                        let (sin, cos) = angle.sin_cos();
                        egui::pos2(
                            icon_center.x + (x * cos - y * sin) * half,
                            icon_center.y + (x * sin + y * cos) * half,
                        )
                    })
                    .collect();
                painter.add(egui::Shape::closed_line(
                    corners,
                    egui::Stroke::new(2.0, egui::Color32::from_rgba_unmultiplied(255, 255, 255, alpha)),
                ));
            }
            if let Some(icon) = self.icon_texture(&ctx) {
                let icon_rect = egui::Rect::from_center_size(icon_center, egui::vec2(icon_size, icon_size));
                painter.image(
                    icon.id(),
                    icon_rect,
                    egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                    egui::Color32::WHITE,
                );
            } else {
                // Placeholder: the game's initial.
                let initial = self.rt.game_name.chars().next().unwrap_or('?').to_string();
                painter.text(
                    icon_center,
                    egui::Align2::CENTER_CENTER,
                    initial,
                    egui::FontId::proportional(icon_size * 0.55),
                    egui::Color32::WHITE,
                );
            }
            let name_y = icon_center.y + icon_size * 0.72 + 26.0;
            painter.text(
                egui::pos2(cx, name_y),
                egui::Align2::CENTER_CENTER,
                &self.rt.game_name,
                egui::FontId::proportional(44.0),
                egui::Color32::WHITE,
            );
            if !self.rt.creator.trim().is_empty() {
                painter.text(
                    egui::pos2(cx, name_y + 40.0),
                    egui::Align2::CENTER_CENTER,
                    format!("by {}", self.rt.creator),
                    egui::FontId::proportional(19.0),
                    egui::Color32::from_gray(190),
                );
            }
            name_y
        }

        /// Joinscript-style menu: black background, shared logo.
        /// Buttons in exact order: Play, Play Offline, Connect, Config
        /// (Play/Connect absent without multiplayer).
        fn menu_frame(&mut self, game: &mut Game, host: &mut dyn GameHost, ui: &mut egui::Ui) {
            let ctx = ui.ctx().clone();
            let rect = ui.available_rect_before_wrap();
            let painter = ui.painter().clone();
            painter.rect_filled(rect, 0.0, egui::Color32::BLACK);
            let cx = rect.center().x;
            let name_y = self.draw_logo(ui, rect);
            let mut y = name_y + 92.0;
            let button_w = 320.0_f32.min(rect.width() - 80.0);
            let button = |ui: &mut egui::Ui, label: &str, y: f32, enabled: bool| -> bool {
                let r = egui::Rect::from_center_size(egui::pos2(cx, y), egui::vec2(button_w, 46.0));
                if !enabled {
                    // Greyed out and not clickable.
                    let painter = ui.painter().clone();
                    painter.rect_filled(r, 8.0, egui::Color32::from_gray(24));
                    painter.rect_stroke(
                        r,
                        8.0,
                        egui::Stroke::new(1.0, egui::Color32::from_gray(55)),
                        egui::StrokeKind::Inside,
                    );
                    painter.text(
                        r.center(),
                        egui::Align2::CENTER_CENTER,
                        label,
                        egui::FontId::proportional(20.0),
                        egui::Color32::from_gray(110),
                    );
                    ui.allocate_rect(r, egui::Sense::hover());
                    return false;
                }
                ui.put(
                    r,
                    egui::Button::new(egui::RichText::new(label).size(20.0).color(egui::Color32::WHITE))
                        .fill(egui::Color32::from_gray(38))
                        .stroke(egui::Stroke::new(1.0, egui::Color32::from_gray(90)))
                        .corner_radius(8.0),
                )
                .clicked()
            };
            match self.screen {
                Screen::Menu => {
                    if self.rt.allow_multiplayer {
                        if button(ui, "Play", y, true) {
                            self.start_host(game, host);
                        }
                        y += 60.0;
                    }
                    if button(ui, "Play Offline", y, true) {
                        self.start_offline(game, host);
                    }
                    y += 60.0;
                    if self.rt.allow_multiplayer {
                        if button(ui, "Connect", y, true) {
                            self.screen = Screen::Connect;
                        }
                        y += 60.0;
                    }
                    if button(ui, "Config", y, true) {
                        self.screen = Screen::Config;
                    }
                }
                Screen::Connect => {
                    painter.text(
                        egui::pos2(cx, y - 18.0),
                        egui::Align2::CENTER_CENTER,
                        "Server IP and port",
                        egui::FontId::proportional(17.0),
                        egui::Color32::from_gray(190),
                    );
                    let ip_rect = egui::Rect::from_center_size(
                        egui::pos2(cx - 62.0, y + 16.0),
                        egui::vec2(button_w - 124.0, 40.0),
                    );
                    ui.put(ip_rect, egui::TextEdit::singleline(&mut self.connect_host).font(egui::FontId::proportional(18.0)));
                    let port_rect = egui::Rect::from_center_size(
                        egui::pos2(cx + button_w / 2.0 - 52.0, y + 16.0),
                        egui::vec2(104.0, 40.0),
                    );
                    ui.put(port_rect, egui::TextEdit::singleline(&mut self.connect_port).font(egui::FontId::proportional(18.0)));
                    y += 78.0;
                    if button(ui, "Connect", y, true) {
                        self.start_connect(game, host);
                    }
                    y += 60.0;
                    if button(ui, "Back", y, true) {
                        self.screen = Screen::Menu;
                    }
                }
                Screen::Config => {
                    let editable = self.rt.allow_config_identity;
                    let fields: [(&str, &mut String); 3] = [
                        ("Username", &mut self.cfg_username),
                        ("Display name", &mut self.cfg_display),
                        ("UserId", &mut self.cfg_user_id),
                    ];
                    for (label, value) in fields {
                        painter.text(
                            egui::pos2(cx - button_w / 2.0, y),
                            egui::Align2::LEFT_CENTER,
                            label,
                            egui::FontId::proportional(16.0),
                            egui::Color32::from_gray(190),
                        );
                        let r = egui::Rect::from_center_size(egui::pos2(cx, y + 30.0), egui::vec2(button_w, 38.0));
                        ui.put(
                            r,
                            egui::TextEdit::singleline(value)
                                .font(egui::FontId::proportional(18.0))
                                .interactive(editable),
                        );
                        y += 82.0;
                    }
                    if !editable {
                        painter.text(
                            egui::pos2(cx, y),
                            egui::Align2::CENTER_CENTER,
                            "Identity is fixed by the game creator.",
                            egui::FontId::proportional(15.0),
                            egui::Color32::from_gray(150),
                        );
                        y += 34.0;
                    }
                    if button(ui, "Save", y, true) {
                        if editable {
                            {
                                let mut cfg = self.rt.config.lock().unwrap_or_else(|e| e.into_inner());
                                cfg.username = self.cfg_username.trim().to_string();
                                cfg.display_name = self.cfg_display.trim().to_string();
                                cfg.user_id = self.cfg_user_id.trim().parse().unwrap_or(0);
                            }
                            save_config(&self.rt);
                            self.notice = Some("Config saved beside the game.".into());
                        }
                        self.screen = Screen::Menu;
                    }
                    y += 60.0;
                    if button(ui, "Back", y, true) {
                        self.screen = Screen::Menu;
                    }
                }
                Screen::InGame => {}
            }
            if let Some(notice) = &self.notice {
                painter.text(
                    egui::pos2(cx, rect.bottom() - 52.0),
                    egui::Align2::CENTER_CENTER,
                    notice,
                    egui::FontId::proportional(15.0),
                    egui::Color32::from_gray(200),
                );
            }
            ctx.request_repaint_after(std::time::Duration::from_millis(16));
        }

        fn loading_overlay(&mut self, ui: &mut egui::Ui) {
            self.loading_gate.note_frame();
            let rect = ui.available_rect_before_wrap();
            let painter = ui.painter().clone();
            painter.rect_filled(rect, 0.0, egui::Color32::BLACK);
            let cx = rect.center().x;
            // Same logo as the menu.
            let name_y = self.draw_logo(ui, rect);
            painter.text(
                egui::pos2(cx, name_y + 92.0),
                egui::Align2::CENTER_CENTER,
                self.loading.as_deref().unwrap_or("Teleporting"),
                egui::FontId::proportional(18.0),
                egui::Color32::from_gray(190),
            );
            let bar_y = rect.bottom() - 26.0;
            painter.rect_filled(
                egui::Rect::from_min_max(egui::pos2(rect.left() + 40.0, bar_y), egui::pos2(rect.right() - 40.0, bar_y + 3.0)),
                1.5,
                egui::Color32::from_gray(55),
            );
            // Bar phase runs from when this loading screen started,
            // not from app start.
            let t = (self.loading_gate.elapsed(Instant::now()).as_secs_f32() * 0.4) % 1.0;
            painter.rect_filled(
                egui::Rect::from_min_max(
                    egui::pos2(rect.left() + 40.0, bar_y),
                    egui::pos2(rect.left() + 40.0 + (rect.width() - 80.0) * t, bar_y + 3.0),
                ),
                1.5,
                egui::Color32::WHITE,
            );
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(16));
        }

        /// Server template: headless listener, immediately; place
        /// instances (main included) start on demand at the first
        /// join/teleport and unload when empty. Console lines go
        /// to stdout; stdin lines run as server Luau in the main
        /// instance while one is running, `quit`/`stop` shuts
        /// down (BindToClose runs).
        pub fn run_server(&mut self) -> i32 {
            let rt = self.rt.clone();
            let port = rt
                .cli_port
                .or_else(|| {
                    let cfg = rt.config.lock().unwrap_or_else(|e| e.into_inner());
                    (cfg.port != 0).then_some(cfg.port)
                })
                .unwrap_or(DEFAULT_PORT);
            let listener = match Listener::bind_standalone(SocketAddr::from(([0, 0, 0, 0], port)), bearer_key(&rt)) {
                Ok(l) => l,
                Err(e) => {
                    eprintln!("{}: could not bind port {port}: {e}", rt.game_name);
                    return 1;
                }
            };
            let mut host = ();
            if !place_exists(rt.main_place_id) {
                eprintln!("{}: main place {} is missing", rt.game_name, rt.main_place_id);
                return 1;
            }
            println!("Starting {} server on port {} (UDP)", rt.game_name, listener.addr().port());
            println!("Place {} (GameId {}), teleport mode: MultiInstance", rt.main_place_id, rt.game_id);
            if rt.sleep_places {
                println!(
                    "No place instance running yet: place {} starts on first join/teleport and unloads when empty",
                    rt.main_place_id
                );
            } else {
                println!(
                    "Sleep Places is off: every place instance starts now and never sleeps, even when empty"
                );
            }
            println!(
                "Players join from the client standalone: Connect, this machine's IP, port {}",
                listener.addr().port()
            );
            println!("Type a server Luau line to run it, or quit to shut down (BindToClose runs).");
            let _ = std::io::stdout().flush();
            let mut manager = HostManager {
                listener,
                // Empty at startup: instances are created on
                // demand by join routing / teleport, main included.
                instances: Vec::new(),
                limbo: Vec::new(),
                next_id: 1,
                rendered_id: 0,
                has_local: false,
                port,
                pending_teleports: Vec::new(),
                pending_joins: Vec::new(),
                closing: Vec::new(),
            };
            if !rt.sleep_places {
                // Every bundled place awake from startup; joins and
                // teleports land in these instances, and empty ones
                // are never unloaded (instance_should_unload).
                let awake = manager.wake_all_places(&rt, &mut host);
                println!(
                    "Place instances awake at startup: {} of {}",
                    awake.len(),
                    rt.places.len()
                );
                let _ = std::io::stdout().flush();
            }
            let (cmd_tx, cmd_rx) = std::sync::mpsc::channel::<String>();
            std::thread::spawn(move || {
                use std::io::BufRead as _;
                let stdin = std::io::stdin();
                for line in stdin.lock().lines() {
                    match line {
                        Ok(line) => {
                            if cmd_tx.send(line).is_err() {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
            });
            let ctx = egui::Context::default();
            let mut dummy = Game::new(None);
            let mut log_seen: HashMap<u64, usize> = HashMap::new();
            let mut last = Instant::now();
            // `quit` begins a graceful close (BindToClose); the loop
            // keeps ticking until every instance has finished closing.
            let mut closing_since: Option<Instant> = None;
            loop {
                let frame_start = Instant::now();
                let dt = frame_start.duration_since(last).as_secs_f32().clamp(0.001, 0.1);
                last = frame_start;
                // Server template: no local player, nothing ever parks.
                manager.tick(&rt, &mut dummy, &mut host, &ctx, dt, false, true);
                for inst in &manager.instances {
                    if let Some(game) = &inst.game {
                        let seen = log_seen.entry(inst.id).or_insert(0);
                        for line in game.log.iter().skip(*seen) {
                            println!("[place {}] {}", inst.place_id, line.text);
                        }
                        *seen = game.log.len();
                    }
                }
                let _ = std::io::stdout().flush();
                while let Ok(line) = cmd_rx.try_recv() {
                    let line = line.trim().to_string();
                    if line == "quit" || line == "stop" {
                        if closing_since.is_none() {
                            closing_since = Some(Instant::now());
                            println!("Shutting down {} server (BindToClose running)", rt.game_name);
                            let _ = std::io::stdout().flush();
                            for inst in manager.instances.iter_mut() {
                                if let Some(game) = inst.game.as_mut() {
                                    game.request_stop(&mut host);
                                }
                            }
                        }
                    } else if !line.is_empty() && closing_since.is_none() {
                        // A console line does not fire up an empty
                        // main instance: instances start on join/
                        // teleport only.
                        match manager
                            .instances
                            .iter_mut()
                            .find(|i| i.place_id == rt.main_place_id && !i.solo_local)
                            .and_then(|inst| inst.game.as_mut())
                        {
                            Some(game) => {
                                if let Some(err) = game.run_luau(rustudio_engine::runtime::Side::Server, &line) {
                                    println!("{err}");
                                }
                            }
                            None => println!(
                                "No main instance running (place {} starts on first join/teleport); command not run",
                                rt.main_place_id
                            ),
                        }
                    }
                }
                if let Some(since) = closing_since {
                    let all_closed = manager.instances.iter().all(|inst| {
                        inst.game
                            .as_ref()
                            .is_none_or(|game| !game.is_playing() || game.close_finished())
                    });
                    // BindToClose gets its own 30 s deadline inside the
                    // session; this is only a hard cap around it.
                    if all_closed || since.elapsed() >= Duration::from_secs(35) {
                        break;
                    }
                }
                let elapsed = frame_start.elapsed();
                if elapsed < Duration::from_millis(16) {
                    std::thread::sleep(Duration::from_millis(16) - elapsed);
                }
            }
            manager.shutdown(&mut dummy, &mut host);
            println!("{} server stopped", rt.game_name);
            0
        }
    }

#[cfg(test)]
    mod tests {
        use super::*;

        fn runtime(allow_config: bool, cfg: Config) -> Runtime {
            Runtime {
                game_name: "Test Game".into(),
                creator: "Tester".into(),
                game_id: 42,
                main_place_id: 7,
                default_identity: ("Default".into(), "Default Display".into(), 100),
                allow_config_identity: allow_config,
                allow_multiplayer: true,
                block_user_id_1: true,
                sleep_places: true,
                debug_logs: false,
                single_file: true,
                template: TemplateKind::Client,
                teleport_mode: TeleportMode::MultiInstance,
                places: vec![(7, "7.rbxl".into(), Vec::new())],
                storage_dir: PathBuf::from("."),
                config: Mutex::new(cfg),
                icon_bytes: None,
                cli_port: None,
            }
        }

        #[test]
        fn derived_creator_id_is_stable_and_nonzero() {
            let a = derived_creator_id(42, 7, "Game", "Maker");
            assert_eq!(a, derived_creator_id(42, 7, "Game", "Maker"));
            assert!((1_000_000_000..=9_999_999_999).contains(&a));
            assert_ne!(a, derived_creator_id(43, 7, "Game", "Maker"));
            assert_ne!(a, derived_creator_id(42, 8, "Game", "Maker"));
        }

        #[test]
        fn guest_teleport_paths_are_mutually_exclusive() {
            use GuestTeleportPath::*;
            // Connected guest, default mode: disconnect/reconnect
            // only — even a stray load_local (host/local) notice
            // cannot also load locally.
            assert_eq!(
                guest_teleport_path(TeleportMode::MultiInstance, false, false, false),
                Reconnect
            );
            assert_eq!(
                guest_teleport_path(TeleportMode::MultiInstance, true, false, false),
                Reconnect
            );
            assert_eq!(
                guest_teleport_path(TeleportMode::HostTeleportsAll, true, false, false),
                Reconnect
            );
            // LocalTeleport mode with load_local: local only.
            assert_eq!(
                guest_teleport_path(TeleportMode::LocalTeleport, true, false, false),
                Local
            );
            // Failure surfaces, no path runs.
            assert_eq!(
                guest_teleport_path(TeleportMode::MultiInstance, false, true, false),
                Failed
            );
            // Already in flight: every second notice/path is
            // suppressed, whatever it asks for — both never fire.
            for mode in [
                TeleportMode::MultiInstance,
                TeleportMode::LocalTeleport,
                TeleportMode::HostTeleportsAll,
            ] {
                for load_local in [false, true] {
                    for failed in [false, true] {
                        assert_eq!(guest_teleport_path(mode, load_local, failed, true), Suppress);
                    }
                }
            }
        }

        #[test]
        fn kick_menu_notice_and_auto_leave_scope() {
            assert_eq!(
                kick_menu_notice("Come back later"),
                "You have been kicked: Come back later"
            );
            assert_eq!(kick_menu_notice(""), "You have been kicked: ");
            // Only a connected guest auto-leaves; host, offline,
            // and a local solo copy keep the dialog.
            assert!(guest_kick_auto_leave(Kind::Guest, true));
            for kind in [Kind::None, Kind::Offline, Kind::Host, Kind::GuestLocal] {
                assert!(!guest_kick_auto_leave(kind, true));
            }
            assert!(!guest_kick_auto_leave(Kind::Guest, false));
        }

        #[test]
        fn empty_instances_unload_main_included() {
            // Server main: carries its Game in the instance, so it
            // is not rendered; empty means unload.
            assert!(instance_should_unload(false, false, 0, false, true));
            // Occupied, rendered (local player's own), local solo,
            // and reconnect-grace instances stay.
            assert!(!instance_should_unload(false, false, 1, false, true));
            assert!(!instance_should_unload(true, false, 0, false, true));
            assert!(!instance_should_unload(false, true, 0, false, true));
            assert!(!instance_should_unload(false, false, 0, true, true));
            // Sleep Places off: empty instances never unload.
            assert!(!instance_should_unload(false, false, 0, false, false));
        }

        /// Sleep Places off on a Server: every bundled place instance
        /// is awake at startup and empty instances survive; with it on
        /// (the default) the same empty instances unload. Ignored by
        /// default for the same process-wide globals as the guest
        /// teleport test; run explicitly:
        ///   cargo test -p rustudio-player --lib -- --ignored sleep_places_off
        #[test]
        #[ignore = "sets process-wide standalone globals; run explicitly"]
        fn sleep_places_off_wakes_every_place_and_never_unloads() {
            std::thread::Builder::new()
                .stack_size(64 * 1024 * 1024)
                .spawn(sleep_places_off_inner)
                .unwrap()
                .join()
                .unwrap();
        }

        fn sleep_places_off_inner() {
            struct Restore;
            impl Drop for Restore {
                fn drop(&mut self) {
                    *RUNTIME
                        .get_or_init(|| RwLock::new(None))
                        .write()
                        .unwrap_or_else(|e| e.into_inner()) = None;
                    rustudio_engine::standalone::clear_standalone();
                }
            }
            let _restore = Restore;
            let mut rt = runtime(true, Config::default());
            rt.template = TemplateKind::Server;
            rt.sleep_places = false;
            rt.main_place_id = 1;
            rt.places = vec![
                (1, "1.rbxl".into(), synthetic_place("PlaceOneMarker")),
                (22, "22.rbxl".into(), synthetic_place("PlaceTwoMarker")),
            ];
            let rt = Arc::new(rt);
            *RUNTIME
                .get_or_init(|| RwLock::new(None))
                .write()
                .unwrap_or_else(|e| e.into_inner()) = Some(rt.clone());
            let listener = Listener::bind_standalone(
                "127.0.0.1:0".parse().unwrap(),
                bearer_key(&rt),
            )
            .expect("bind listener");
            let port = listener.addr().port();
            let mut manager = HostManager {
                listener,
                instances: Vec::new(),
                limbo: Vec::new(),
                next_id: 1,
                rendered_id: 0,
                has_local: false,
                port,
                pending_teleports: Vec::new(),
                pending_joins: Vec::new(),
                closing: Vec::new(),
            };
            // Both places awake at boot, nobody in either.
            let awake = manager.wake_all_places(&rt, &mut ());
            assert_eq!(awake, vec![1, 22]);
            assert_eq!(manager.instances.len(), 2);
            assert!(manager
                .instances
                .iter()
                .all(|i| i.game.as_ref().is_some_and(|g| g.is_playing())));
            // Empty and never sleeping: unload pass keeps both.
            manager.unload_empty(&rt, &mut ());
            assert_eq!(manager.instances.len(), 2, "empty instances slept");
            // A join/teleport target finds the awake instance.
            assert!(manager.hosted_place(22, u64::MAX).is_some());
            // Sleep Places on (default): the same empty instances unload.
            let mut sleeping = runtime(true, Config::default());
            sleeping.template = TemplateKind::Server;
            sleeping.sleep_places = true;
            manager.unload_empty(&sleeping, &mut ());
            assert!(manager.instances.is_empty(), "empty instances stayed awake");
        }

        #[test]
        fn host_survives_panic_in_teleport_processing() {
            let rt = runtime(true, Config::default());
            // A panic while processing a client's teleport must not
            // close the host/server.
            let contained: Option<()> = contain_host_panic(&rt, "teleport processing", || {
                panic!("simulated teleport crash");
            });
            assert!(contained.is_none());
            // And normal steps still run and return their value.
            assert_eq!(contain_host_panic(&rt, "teleport processing", || 7), Some(7));
        }

        #[test]
        fn big_stack_creation_thread_and_panic_containment() {
            // Deep recursion that would overflow a 1 MiB frame
            // thread completes on the 64 MiB creation thread.
            fn deep(n: u32) -> u32 {
                let frame = [0u8; 4096];
                if n == 0 {
                    frame[0] as u32
                } else {
                    deep(n - 1) + frame[1] as u32 + 1
                }
            }
            assert_eq!(on_big_stack("test-big-stack", || deep(2000)), Some(2000));
            // A panic in creation is contained: None, host survives.
            assert_eq!(
                on_big_stack::<u32>("test-big-stack-panic", || panic!("simulated creation crash")),
                None
            );
        }

        /// Synthetic place bytes with a marker part (the guest doc
        /// proves which place it is in by the marker's presence).
        fn synthetic_place(marker: &str) -> Vec<u8> {
            use rbx_dom_weak::types::{CFrame, Vector3};
            let mut doc = Document::new_place();
            doc.ensure_services();
            let ws = doc.workspace().unwrap();
            for (name, y) in [("Baseplate", -1.0f32), (marker, 2.0)] {
                doc.dom.insert(
                    ws,
                    rbx_dom_weak::InstanceBuilder::new("Part")
                        .with_name(name)
                        .with_property("Anchored", true)
                        .with_property("Size", Vector3::new(256.0, 2.0, 256.0))
                        .with_property(
                            "CFrame",
                            CFrame::new(Vector3::new(0.0, y, 0.0), CFrame::identity().orientation),
                        ),
                );
            }
            doc.encode_all(false).unwrap()
        }

        fn guest_has_marker(game: &Game, marker: &str) -> bool {
            let in_doc = |doc: &Document| {
                doc.workspace()
                    .is_some_and(|ws| doc.find_named(ws, marker).is_some())
            };
            in_doc(&game.doc)
                || game
                    .play
                    .as_ref()
                    .and_then(|s| s.other_doc.as_ref())
                    .is_some_and(in_doc)
        }

        /// The maintainer protocol over the in-process transport
        /// (UDP is seccomp-blocked in this VM, so the QUIC link is
        /// replaced by the local link; every other code path —
        /// HostManager tick, memo queue/grace, join routing,
        /// big-stack destination creation, guest notice/rejoin — is
        /// the shipped one): a guest joins place 1 as CLIENT (never
        /// host), a server TeleportAsync sends only the guest to
        /// place 22, then back to 1, three cycles, for both a
        /// Client-hosting Play host and a dedicated Server manager.
        /// The host must survive every leg and the guest must land
        /// in the destination with the old place unloaded.
        // Ignored by default: it sets process-wide standalone
        // globals (runtime + engine config) that break parallel
        // tests in this binary. Run explicitly:
        //   cargo test -p rustudio-player --lib -- --ignored guest_teleport_there_and_back
        #[test]
        #[ignore = "sets process-wide standalone globals; run explicitly"]
        fn guest_teleport_there_and_back_hosting_and_server() {
            // Destination creation nests a place load; production
            // runs it on a 64 MiB stack, the test thread does not.
            std::thread::Builder::new()
                .stack_size(64 * 1024 * 1024)
                .spawn(guest_teleport_there_and_back_inner)
                .unwrap()
                .join()
                .unwrap();
        }

        fn guest_teleport_there_and_back_inner() {
            struct Restore;
            impl Drop for Restore {
                fn drop(&mut self) {
                    *RUNTIME
                        .get_or_init(|| RwLock::new(None))
                        .write()
                        .unwrap_or_else(|e| e.into_inner()) = None;
                    rustudio_engine::standalone::clear_standalone();
                    rustudio_engine::play_teleport::clear_request();
                    rustudio_engine::play_teleport::set_in_flight(false);
                    rustudio_engine::play_teleport::set_arrival(None);
                }
            }
            let _restore = Restore;
            for has_local in [true, false] {
                let mut rt = runtime(true, Config::default());
                rt.game_id = 123;
                rt.main_place_id = 1;
                rt.default_identity = ("Host".into(), "Host".into(), 1);
                rt.places = vec![
                    (1, "1.rbxl".into(), synthetic_place("OriginMarker")),
                    (22, "22.rbxl".into(), synthetic_place("DestMarker")),
                ];
                rt.template = if has_local {
                    TemplateKind::Client
                } else {
                    TemplateKind::Server
                };
                let rt = Arc::new(rt);
                *RUNTIME
                    .get_or_init(|| RwLock::new(None))
                    .write()
                    .unwrap_or_else(|e| e.into_inner()) = Some(rt.clone());
                rustudio_engine::standalone::set_standalone(
                    rustudio_engine::standalone::StandaloneConfig {
                        game_id: 123,
                        place_ids: vec![1, 22],
                        teleport_mode: EngineTeleportMode::MultiInstance,
                        server_template: !has_local,
                        creator_id: 1,
                        creator_is_local_identity: false,
                        block_user_id_1: true,
                    },
                );
                let listener = Listener::bind_standalone(
                    "127.0.0.1:0".parse().unwrap(),
                    bearer_key(&rt),
                )
                .expect("bind listener");
                let port = listener.addr().port();
                let mut rendered = Game::new(None);
                rendered.fixed_dt = Some(1.0 / 60.0);
                rendered.keep_game_settings = false;
                let main_game = if has_local {
                    rendered.doc = place_document(1).expect("main place");
                    rendered.start_play(RunMode::Play, &mut (), false, live_ids(&rt, 1));
                    assert!(rendered.is_playing(), "host session started");
                    None
                } else {
                    Some(new_instance_game(&rt, 1, &mut (), false).expect("server main instance"))
                };
                let mut manager = HostManager {
                    listener,
                    instances: vec![Instance {
                        id: 1,
                        place_id: 1,
                        game: main_game,
                        peers: Vec::new(),
                        local: has_local,
                        solo_local: false,
                        keep_until: None,
                    }],
                    limbo: Vec::new(),
                    next_id: 2,
                    rendered_id: 1,
                    has_local,
                    port,
                    pending_teleports: Vec::new(),
                    pending_joins: Vec::new(),
                    closing: Vec::new(),
                };
                // Guest joins place 1 as a client over the local link.
                let guest_identity = ("Guest".to_string(), "Guest".to_string(), 999i64);
                let mut guest_game = Game::new(None);
                guest_game.fixed_dt = Some(1.0 / 60.0);
                guest_game.keep_game_settings = false;
                let mut guest_net: Option<Network> = None;
                let ctx = egui::Context::default();
                let join_guest = |manager: &mut HostManager,
                                      rendered: &mut Game,
                                      guest_game: &mut Game,
                                      guest_net: &mut Option<Network>,
                                      target: u64,
                                      source: u64| {
                    let (peer_link, guest_link) = crate::play::network::local_pair();
                    manager.pending_joins.push((
                        Peer::rejoin(0, peer_link, None, false),
                        Instant::now(),
                    ));
                    let mut net = Network::Guest(crate::play::network::Guest::new_local(
                        guest_link,
                        "Guest".into(),
                        None,
                    ));
                    net.send_hello_v2(guest_identity.clone(), target, source, None, false)
                        .expect("hello");
                    *guest_net = Some(net);
                    let marker = if target == 22 { "DestMarker" } else { "OriginMarker" };
                    let gone = if target == 22 { "OriginMarker" } else { "DestMarker" };
                    let mut joined = false;
                    for _ in 0..1200 {
                        manager.tick(&rt, rendered, &mut (), &ctx, 1.0 / 60.0, false, true);
                        if let Some(net) = guest_net.as_mut() {
                            let _ = net.tick(guest_game, &mut (), &ctx, 1.0 / 60.0, false);
                        }
                        if guest_game.play.is_some() && guest_has_marker(guest_game, marker) {
                            joined = true;
                            break;
                        }
                    }
                    assert!(
                        joined,
                        "guest joined place {target} (has_local={has_local}); playing={}",
                        guest_game.play.is_some()
                    );
                    assert!(
                        !guest_has_marker(guest_game, gone),
                        "old place unloaded after joining {target} (has_local={has_local})"
                    );
                };
                join_guest(&mut manager, &mut rendered, &mut guest_game, &mut guest_net, 1, 0);
                // Wait, like a player standing in the place, then
                // teleport the guest only, there and back, x3.
                for cycle in 0..3 {
                    for (from, to) in [(1u64, 22u64), (22, 1)] {
                        for _ in 0..120 {
                            manager.tick(&rt, &mut rendered, &mut (), &ctx, 1.0 / 60.0, false, true);
                            if let Some(net) = guest_net.as_mut() {
                                let _ = net.tick(&mut guest_game, &mut (), &ctx, 1.0 / 60.0, false);
                            }
                        }
                        // Server script in the source instance
                        // teleports only the guest (the touch brick).
                        let code = format!(
                            "local ps=game:GetService('Players'):GetPlayers() \
                             local g=nil for _,p in ipairs(ps) do if p.UserId==999 then g=p end end \
                             assert(g,'guest player present') \
                             game:GetService('TeleportService'):TeleportAsync({to},{{g}})"
                        );
                        let err = if manager.is_rendered(
                            manager
                                .instances
                                .iter()
                                .position(|i| i.place_id == from && !i.solo_local)
                                .expect("source instance"),
                        ) {
                            rendered.run_luau(rustudio_engine::runtime::Side::Server, &code)
                        } else {
                            let idx = manager
                                .instances
                                .iter()
                                .position(|i| i.place_id == from && !i.solo_local)
                                .expect("source instance");
                            manager.instances[idx]
                                .game
                                .as_mut()
                                .expect("source game")
                                .run_luau(rustudio_engine::runtime::Side::Server, &code)
                        };
                        assert_eq!(err, None, "teleport script cycle {cycle} {from}->{to}");
                        // Guest must receive the memo (notice), with
                        // the host still alive afterwards.
                        let mut notice = None;
                        for _ in 0..600 {
                            manager.tick(&rt, &mut rendered, &mut (), &ctx, 1.0 / 60.0, false, true);
                            if let Some(net) = guest_net.as_mut() {
                                let _ = net.tick(&mut guest_game, &mut (), &ctx, 1.0 / 60.0, false);
                                if let Some(tp) = net.take_teleport_notice() {
                                    notice = Some(tp);
                                    break;
                                }
                            }
                        }
                        let notice = notice.unwrap_or_else(|| {
                            panic!(
                                "guest got teleport memo cycle {cycle} {from}->{to} (has_local={has_local})"
                            )
                        });
                        assert_eq!(notice.place_id, to);
                        assert!(notice.failed.is_none());
                        // Teleport cleanup: no clone rig/player/slot
                        // left in the source place (the Server main
                        // instance used to keep all three), and an
                        // emptied source instance unloads (main
                        // included) instead of staying running.
                        {
                            let src = manager
                                .instances
                                .iter()
                                .find(|i| i.place_id == from && !i.solo_local);
                            match src {
                                None => assert!(
                                    !(has_local && from == 1),
                                    "host's rendered main instance must stay (cycle {cycle})"
                                ),
                                Some(inst) => {
                                    let doc = if inst.game.is_none() {
                                        &rendered.doc
                                    } else {
                                        &inst.game.as_ref().expect("source game").doc
                                    };
                                    let players = doc
                                        .find_child(doc.dom.root_ref(), "Players")
                                        .map(|ps| {
                                            doc.dom
                                                .get_by_ref(ps)
                                                .map(|inst| inst.children().to_vec())
                                                .unwrap_or_default()
                                                .into_iter()
                                                .filter(|c| {
                                                    doc.dom
                                                        .get_by_ref(*c)
                                                        .is_some_and(|i| i.name == "Guest")
                                                })
                                                .count()
                                        })
                                        .unwrap_or(0);
                                    assert_eq!(
                                        players, 0,
                                        "guest player left behind in place {from} (has_local={has_local}, cycle {cycle})"
                                    );
                                    let rigs = doc
                                        .workspace()
                                        .map(|ws| {
                                            doc.dom
                                                .get_by_ref(ws)
                                                .map(|inst| inst.children().to_vec())
                                                .unwrap_or_default()
                                                .into_iter()
                                                .filter(|c| {
                                                    doc.dom
                                                        .get_by_ref(*c)
                                                        .is_some_and(|i| i.name == "Guest")
                                                })
                                                .count()
                                        })
                                        .unwrap_or(0);
                                    assert_eq!(
                                        rigs, 0,
                                        "clone rig left behind in place {from} (has_local={has_local}, cycle {cycle})"
                                    );
                                }
                            }
                        }
                        // Client teleport: disconnect, reconnect
                        // declaring the destination (fresh local
                        // link here; QUIC in the shipped path).
                        guest_net = None;
                        if guest_game.is_playing() {
                            guest_game.stop_play(&mut ());
                        }
                        join_guest(
                            &mut manager,
                            &mut rendered,
                            &mut guest_game,
                            &mut guest_net,
                            to,
                            from,
                        );
                    }
                }
                // Server-side kick of the connected guest (single
                // guest on a Server manager included): the guest
                // is actually told the reason, then leaves; the
                // host removes its slot/player/rig and an emptied
                // main instance unloads.
                {
                    let code = "local ps=game:GetService('Players'):GetPlayers() \
                                local g=nil for _,p in ipairs(ps) do if p.UserId==999 then g=p end end \
                                assert(g,'guest player present') g:Kick('Come back later')";
                    let idx = manager
                        .instances
                        .iter()
                        .position(|i| i.place_id == 1 && !i.solo_local)
                        .expect("main instance");
                    let err = if manager.is_rendered(idx) {
                        rendered.run_luau(rustudio_engine::runtime::Side::Server, code)
                    } else {
                        manager.instances[idx]
                            .game
                            .as_mut()
                            .expect("main game")
                            .run_luau(rustudio_engine::runtime::Side::Server, code)
                    };
                    assert_eq!(err, None, "kick script (has_local={has_local})");
                    let mut kick = None;
                    for _ in 0..600 {
                        manager.tick(&rt, &mut rendered, &mut (), &ctx, 1.0 / 60.0, false, true);
                        if let Some(net) = guest_net.as_mut() {
                            let _ = net.tick(&mut guest_game, &mut (), &ctx, 1.0 / 60.0, false);
                            if let Some(reason) = net.take_kick_notice() {
                                kick = Some(reason);
                                break;
                            }
                        }
                    }
                    assert_eq!(
                        kick.as_deref(),
                        Some("Come back later"),
                        "guest told the kick reason (has_local={has_local})"
                    );
                    // The guest leaves on receipt (the app's staged
                    // disconnect); the host cleans up behind it.
                    guest_net = None;
                    if guest_game.is_playing() {
                        guest_game.stop_play(&mut ());
                    }
                    for _ in 0..120 {
                        manager.tick(&rt, &mut rendered, &mut (), &ctx, 1.0 / 60.0, false, true);
                    }
                    let main = manager
                        .instances
                        .iter()
                        .find(|i| i.place_id == 1 && !i.solo_local);
                    if has_local {
                        // Host's rendered main stays, guest gone.
                        let inst = main.expect("host main instance stays");
                        assert!(inst.peers.is_empty(), "kicked guest peer removed");
                    } else {
                        // Empty Server main unloads; it recreates on
                        // the next join/teleport.
                        assert!(main.is_none(), "empty Server main instance unloaded");
                    }
                }
                manager.shutdown(&mut rendered, &mut ());
            }
        }

        #[test]
        fn sanitize_rejects_traversal() {
            assert_eq!(sanitize("a/b.png"), Some(PathBuf::from("a/b.png")));
            assert_eq!(sanitize("../evil"), None);
            assert_eq!(sanitize("a/../../evil"), None);
            assert_eq!(sanitize(""), None);
        }

        #[test]
        fn bundled_asset_id_parsing() {
            assert_eq!(bundled_asset_id("999"), Some(999));
            assert_eq!(bundled_asset_id("999.png"), Some(999));
            assert_eq!(bundled_asset_id("999.anim.rbxm"), Some(999));
            assert_eq!(bundled_asset_id("icon.png"), None);
            assert_eq!(bundled_asset_id("sub/999"), None);
            assert_eq!(bundled_asset_id(""), None);
            // Disk store priority: bare id beats .png.
            assert!(bundled_asset_priority("999") < bundled_asset_priority("999.png"));
        }

        #[test]
        fn bearer_key_is_game_derived_and_stable() {
            let a = runtime(true, Config::default());
            let b = runtime(true, Config::default());
            assert_eq!(bearer_key(&a), bearer_key(&b));
            let mut c = runtime(true, Config::default());
            c.game_id = 43;
            assert_ne!(bearer_key(&a), bearer_key(&c));
        }

        #[test]
        fn generated_user_id_range_and_source_decision() {
            use rand::SeedableRng as _;
            let mut rng = rand::rngs::StdRng::seed_from_u64(7);
            for _ in 0..10_000 {
                let id = random_user_id(&mut rng);
                assert!(is_generated_user_id(id), "{id} not 10-digit");
                assert_eq!(id.to_string().len(), 10);
            }
            // Profile default set: it wins, even over a stored id.
            assert_eq!(user_id_source(42, 1_234_567_890), UserIdSource::Profile(42));
            assert_eq!(user_id_source(42, 0), UserIdSource::Profile(42));
            // No profile default: the persisted generated id is reused
            // across launches.
            assert_eq!(
                user_id_source(0, 1_234_567_890),
                UserIdSource::Stored(1_234_567_890)
            );
            // Nothing stored (or an unusable value): generate + persist.
            assert_eq!(user_id_source(0, 0), UserIdSource::GenerateAndPersist);
            assert_eq!(user_id_source(0, 999), UserIdSource::GenerateAndPersist);
            assert_eq!(user_id_source(0, -5), UserIdSource::GenerateAndPersist);
        }

        #[test]
        fn generated_user_id_persists_in_config_and_config_overrides() {
            // The config file is the persistence point: the generated
            // id round-trips through it.
            let cfg = Config { generated_user_id: 9_876_543_210, ..Default::default() };
            let text = serde_json::to_string(&cfg).unwrap();
            let back: Config = serde_json::from_str(&text).unwrap();
            assert_eq!(back.generated_user_id, 9_876_543_210);
            // An old config without the field still loads (default 0,
            // so one is generated on that startup).
            let old: Config = serde_json::from_str("{}").unwrap();
            assert_eq!(old.generated_user_id, 0);
            // Generated id as the default identity: used offline/host/
            // guest, and a Config edit overrides it.
            let mut rt = runtime(true, Config::default());
            rt.default_identity.2 = 9_876_543_210;
            assert_eq!(config_identity(&rt).2, 9_876_543_210);
            let cfg = Config {
                username: "Custom".into(),
                user_id: 555,
                generated_user_id: 9_876_543_210,
                ..Default::default()
            };
            rt.config = Mutex::new(cfg);
            assert_eq!(config_identity(&rt).2, 555);
            // Config identity disallowed: generated default stands.
            let mut rt = runtime(false, Config {
                username: "Custom".into(),
                user_id: 555,
                ..Default::default()
            });
            rt.default_identity.2 = 9_876_543_210;
            assert_eq!(config_identity(&rt).2, 9_876_543_210);
        }

        #[test]
        fn loading_gate_needs_300ms_and_two_frames() {
            let t0 = Instant::now();
            let mut gate = LoadingGate::new();
            gate.show(TELEPORT_MIN_LOADING, t0);
            assert!(!gate.met(t0 + Duration::from_millis(299)));
            // Time alone is not enough: no frames drawn yet.
            assert!(!gate.met(t0 + Duration::from_millis(300)));
            gate.note_frame();
            assert!(!gate.met(t0 + Duration::from_millis(300)));
            gate.note_frame();
            assert!(gate.met(t0 + Duration::from_millis(300)));
            // Re-showing for the next teleport phase keeps the
            // original start and frame count.
            gate.show(TELEPORT_MIN_LOADING, t0 + Duration::from_millis(250));
            assert!(gate.met(t0 + Duration::from_millis(300)));
            gate.clear();
            assert!(gate.met(t0));
            // Zero minimum (joining/leaving) never blocks.
            gate.show(Duration::ZERO, t0);
            assert!(gate.met(t0));
        }

        #[test]
        fn debug_logs_gate_standalone_log_file() {
            let dir = std::env::temp_dir().join(format!(
                "rustudio-debug-logs-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let mut rt = runtime(true, Config::default());
            rt.storage_dir = dir.clone();
            // Default (Debug logs off): no file is created.
            teleport_log(&rt, "default export phase");
            assert!(!dir.join("standalone.log").exists());
            // Enabled: the file is created and written.
            rt.debug_logs = true;
            teleport_log(&rt, "debug export phase");
            let text = std::fs::read_to_string(dir.join("standalone.log")).unwrap();
            assert!(text.contains("debug export phase"), "{text}");
            assert!(!text.contains("default export phase"), "{text}");
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn config_identity_only_when_profile_allows() {
            let cfg = Config {
                username: "Custom".into(),
                display_name: String::new(),
                user_id: 555,
                ..Default::default()
            };
            assert_eq!(
                config_identity(&runtime(true, cfg.clone())),
                ("Custom".to_string(), "Custom".to_string(), 555)
            );
            assert_eq!(
                config_identity(&runtime(false, cfg)),
                ("Default".to_string(), "Default Display".to_string(), 100)
            );
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub use imp::*;

