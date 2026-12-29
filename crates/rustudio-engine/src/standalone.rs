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
use std::sync::{Mutex, OnceLock};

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
    /// Emulated `game.CreatorId`. A standalone emulates a published
    /// game (local DataStores beside the exe), so scripts must not see
    /// the unpublished-place `CreatorId == 0`: generic settings/admin
    /// systems gate saving on it and would apply changes without ever
    /// writing them. The export profile's default UserId when set
    /// (the same in every copy, guests included), else a stable id
    /// derived from the game identity.
    pub creator_id: i64,
    /// The profile set no default UserId, so `creator_id` is only the
    /// derived stand-in guests see; a locally hosted/offline session
    /// instead presents the host's own identity as the creator, so
    /// the host keeps owner permissions in their own game.
    pub creator_is_local_identity: bool,
    /// Refuse connected guests joining with UserId 1 (export
    /// profile "Block UserId 1", on by default). The host's own
    /// player and Play Offline never pass the join gate.
    pub block_user_id_1: bool,
}

/// The join gate for "Block UserId 1": a connected guest (never the
/// host's own player) declaring UserId 1 is refused while enabled.
pub fn guest_join_blocked(block_enabled: bool, is_host: bool, user_id: i64) -> bool {
    block_enabled && !is_host && user_id == 1
}

/// Whether this standalone refuses guests joining with UserId 1
/// (false outside a standalone, e.g. studio playtests).
pub fn block_user_id_1() -> bool {
    config().is_some_and(|cfg| cfg.block_user_id_1)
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

/// Leaves standalone mode (tests that enter it restore the process).
pub fn clear_standalone() {
    *config_cell().lock().unwrap_or_else(|e| e.into_inner()) = None;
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

/// The emulated `game.CreatorId` (0 outside a standalone).
pub fn creator_id() -> i64 {
    config().map_or(0, |cfg| cfg.creator_id)
}

/// Whether a locally hosted session should present the host's own
/// identity as `game.CreatorId` instead of [`creator_id`].
pub fn creator_is_local_identity() -> bool {
    config().is_some_and(|cfg| cfg.creator_is_local_identity)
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

#[cfg(test)]
mod tests {
    use super::guest_join_blocked;

    #[test]
    fn block_user_id_1_gate() {
        // Enabled: a guest claiming UserId 1 is refused.
        assert!(guest_join_blocked(true, false, 1));
        // The host's own player is exempt, even as UserId 1.
        assert!(!guest_join_blocked(true, true, 1));
        // Other guests join normally.
        assert!(!guest_join_blocked(true, false, 2));
        assert!(!guest_join_blocked(true, false, 0));
        // Disabled: current behaviour, UserId 1 guests allowed.
        assert!(!guest_join_blocked(false, false, 1));
    }
}
