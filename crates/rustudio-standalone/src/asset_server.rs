//! The Asset Server setting: an alternative asset-delivery base the user
//! types in full, protocol included (e.g.
//! `http://localhost:8000/v1/asset?id=`). Every asset request appends
//! just the asset id to the prefix, so any endpoint shape works.
//! `None` means official Roblox asset delivery (signed-out for public
//! assets, the signed-in session/token where that is needed); setting a
//! prefix never touches login.
//!
//! Persisted as JSON in the user's config folder. After loading, saving
//! or resetting, hand the prefix to the fetcher with
//! `rustudio_core::assets::set_asset_server_prefix(config.prefix)`.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AssetServerConfig {
    /// Full URL prefix; the asset id is appended verbatim. `None` (or a
    /// blank string, normalized to `None`) is official delivery.
    pub prefix: Option<String>,
}

impl AssetServerConfig {
    fn normalized(self) -> Self {
        AssetServerConfig {
            prefix: self
                .prefix
                .map(|prefix| prefix.trim().to_string())
                .filter(|prefix| !prefix.is_empty()),
        }
    }
}

/// The request URL for `id` on an asset server: prefix + id, nothing else.
pub fn asset_url(prefix: &str, id: u64) -> String {
    format!("{prefix}{id}")
}

/// Where the config persists: `<config dir>/rustudio/asset-server.json`,
/// beside the studio's own settings file.
pub fn asset_server_config_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("rustudio")
        .join("asset-server.json")
}

pub(crate) fn load_from(path: &Path) -> AssetServerConfig {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<AssetServerConfig>(&bytes).ok())
        .unwrap_or_default()
        .normalized()
}

pub(crate) fn save_to(path: &Path, config: &AssetServerConfig) -> Result<(), String> {
    let config = config.clone().normalized();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("creating {}: {e}", parent.display()))?;
    }
    let text =
        serde_json::to_string_pretty(&config).map_err(|e| format!("asset server config: {e}"))?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, text).map_err(|e| format!("writing {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("writing {}: {e}", path.display()))
}

/// The saved config, or the default (official delivery) when none was
/// saved or the file is unreadable.
pub fn load_asset_server_config() -> AssetServerConfig {
    load_from(&asset_server_config_path())
}

/// Persists `config` (blank prefix = official delivery).
pub fn save_asset_server_config(config: &AssetServerConfig) -> Result<(), String> {
    save_to(&asset_server_config_path(), config)
}

/// Back to official delivery; returns the reset config.
pub fn reset_asset_server_config() -> Result<AssetServerConfig, String> {
    let config = AssetServerConfig::default();
    save_asset_server_config(&config)?;
    Ok(config)
}
