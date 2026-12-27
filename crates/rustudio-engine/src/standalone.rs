//! Standalone (exported game) runtime state for the engine.
//!
//! The player binary sets this once at startup when it finds an embedded
//! standalone payload (see `crates/rustudio-player/src/standalone.rs`).
//! Everything here is process-wide because a standalone process runs exactly
//! one game (possibly several place instances of it), never the editor.
//!
//! Effects of standalone mode in the engine:
//! - `RunService:IsStudio()` is false in every World created afterwards
//!   (`runtime::World::with_document` reads [`is_standalone`]).
//! - The Developer Console cannot execute server commands:
//!   `LogService:ExecuteScript` is a no-op on the server side
//!   (`domains::services`). Client-side console commands still run locally,
//!   as in the real client.
//! - `TeleportService` resolves places against the payload's place list
//!   instead of Roblox web APIs (`domains::web_social_teleport`).
//! - Identity is established locally (export profile / config / the
//!   players already in the game) and never resolved against Roblox:
//!   name/id lookups, user-info, friends/groups, account identity and
//!   avatar-by-user-id fetches answer from the local players or fail
//!   offline, never with a real Roblox name/avatar
//!   ([`blocks_identity_lookup`]; `domains::players_chat`,
//!   `domains::players_chat_web`, `domains::avatar_web`,
//!   `domains::web_social_http`, `domains::services_http`, `avatar`).
//!   Studio sign-in/token behaviour is untouched: this only applies
//!   once a standalone payload has entered standalone mode.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

/// How `TeleportService` behaves between place instances in multiplayer.
/// Mirrors `rustudio_standalone::TeleportMode` (the engine does not depend
/// on the standalone crate, so the player translates).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TeleportMode {
    /// Host teleports everyone; nobody else can teleport.
    HostTeleportsAll,
    /// The teleported player loads the place locally, temporarily leaving
    /// the server scene while keeping the connection.
    LocalTeleport,
    /// Default: the host runs a separate replication instance per place on
    /// the same connection/port; teleported clients join it like a normal
    /// join. Empty instances unload.
    #[default]
    MultiInstance,
}

#[derive(Clone, Debug, Default)]
pub struct StandaloneConfig {
    /// Emulated `game.GameId` from the export profile.
    pub game_id: u64,
    /// Place ids present in the payload (`<PlaceId>.rbxl` files).
    pub place_ids: Vec<u64>,
    pub teleport_mode: TeleportMode,
    /// Server template (headless, no menu): TeleportService is always
    /// MultiInstance regardless of the profile.
    pub server_template: bool,
}

static CONFIG: OnceLock<Mutex<Option<StandaloneConfig>>> = OnceLock::new();
static DATASTORE_DIR: OnceLock<Mutex<Option<PathBuf>>> = OnceLock::new();

fn config_cell() -> &'static Mutex<Option<StandaloneConfig>> {
    CONFIG.get_or_init(|| Mutex::new(None))
}

/// Enters standalone mode. Call once, before any Play session starts.
pub fn set_standalone(cfg: StandaloneConfig) {
    *config_cell().lock().unwrap_or_else(|e| e.into_inner()) = Some(cfg);
}

/// Whether real-Roblox identity lookups are blocked: standalone mode
/// (engine flag, or the core asset layer's standalone-offline folder —
/// the player sets both, either alone means an exported game). When
/// true, a UserId/name/avatar must come from the established local
/// identity (profile/config/players in the game) or fail offline;
/// nothing may ask Roblox who a user is.
pub fn blocks_identity_lookup() -> bool {
    is_standalone() || rustudio_core::assets::standalone_offline_dir().is_some()
}

pub fn is_standalone() -> bool {
    config_cell()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_some()
}

pub fn config() -> Option<StandaloneConfig> {
    config_cell()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// The effective teleport mode (server template forces MultiInstance).
pub fn teleport_mode() -> TeleportMode {
    match config() {
        Some(cfg) if cfg.server_template => TeleportMode::MultiInstance,
        Some(cfg) => cfg.teleport_mode,
        None => TeleportMode::MultiInstance,
    }
}

/// Whether the payload contains a place file for `place_id`.
pub fn known_place(place_id: u64) -> bool {
    config().is_some_and(|cfg| cfg.place_ids.contains(&place_id))
}

pub fn game_id() -> u64 {
    config().map_or(0, |cfg| cfg.game_id)
}

/// Directory the DataStore savefile lives in (beside the standalone exe).
/// The player sets this at startup; the DataStore domain
/// (`domains::data`, owned by another slice) is expected to read it via
/// [`datastore_savefile_dir`] or its own setter of the same name. Creation
/// is lazy and read-only tolerant on the DataStore side: nothing here
/// touches the disk.
pub fn set_datastore_savefile_dir(dir: Option<PathBuf>) {
    *DATASTORE_DIR
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = dir;
}

pub fn datastore_savefile_dir() -> Option<PathBuf> {
    DATASTORE_DIR
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// Key/value persistence for DataStore savefiles where there is no
/// filesystem folder to pin (the Web standalone: IndexedDB). The host
/// installs load/save callbacks once at startup; the DataStore domain
/// then reads/writes its savefile JSON through them under the same
/// file name it would use on disk (`universe-<id>.json`, …), created
/// lazily on first write exactly like the file. Setting this also
/// forces local DataStore mode, like pinning a savefile folder.
pub type DatastoreLoad = Arc<dyn Fn(&str) -> Option<Vec<u8>> + Send + Sync>;
pub type DatastoreSave = Arc<dyn Fn(&str, &[u8]) + Send + Sync>;

static DATASTORE_STORAGE: OnceLock<Mutex<Option<(DatastoreLoad, DatastoreSave)>>> =
    OnceLock::new();

fn datastore_storage_cell() -> &'static Mutex<Option<(DatastoreLoad, DatastoreSave)>> {
    DATASTORE_STORAGE.get_or_init(|| Mutex::new(None))
}

pub fn set_datastore_storage(load: DatastoreLoad, save: DatastoreSave) {
    *datastore_storage_cell()
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some((load, save));
}

pub fn has_datastore_storage() -> bool {
    datastore_storage_cell()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_some()
}

pub fn datastore_storage_load(key: &str) -> Option<Vec<u8>> {
    let load = datastore_storage_cell()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|(load, _)| load.clone())?;
    load(key)
}

pub fn datastore_storage_save(key: &str, bytes: &[u8]) {
    let save = datastore_storage_cell()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|(_, save)| save.clone());
    if let Some(save) = save {
        save(key, bytes);
    }
}
