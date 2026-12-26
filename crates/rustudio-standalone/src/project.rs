//! Offline projects: a Godot-like folder of `<PlaceId>.rbxl` files plus
//! an `assets/` folder that takes priority when the project is loaded
//! and is auto-cached into on HTTP 200 asset fetches (the fetching side
//! is `rustudio_core::assets::set_offline_project_assets_dir`).

use crate::PlaceEntry;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Marker/project file inside an offline project folder. Holds the main
/// scene choice: `{"main_place_id": 123}`.
pub const OFFLINE_PROJECT_FILE: &str = "offline-project.json";

/// An offline project folder as scanned from disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfflineProject {
    pub root: PathBuf,
    /// Every `<PlaceId>.rbxl` in the folder, sorted by PlaceId.
    pub places: Vec<PlaceEntry>,
    /// The main scene: the project file's choice, else the first place,
    /// else 0 when the folder holds no places.
    pub main_place_id: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct ProjectFile {
    main_place_id: u64,
}

/// The project's asset folder: `<root>/assets`, flat `<asset_id>` or
/// `<asset_id>.<ext>` files like the local asset store.
pub fn offline_project_assets_dir(root: &Path) -> PathBuf {
    root.join("assets")
}

/// Whether `root` is an offline project folder (carries the project
/// file [`save_offline_project`] writes).
pub fn is_offline_project(root: &Path) -> bool {
    root.join(OFFLINE_PROJECT_FILE).is_file()
}

/// Scans a folder for `<PlaceId>.rbxl` place files and reads the main
/// scene from the project file when present. Works on a folder that is
/// not (yet) marked as an offline project; [`is_offline_project`] is the
/// marker check.
pub fn scan_offline_project(root: &Path) -> Result<OfflineProject, String> {
    let entries = std::fs::read_dir(root)
        .map_err(|e| format!("reading project folder {}: {e}", root.display()))?;
    let mut places: Vec<PlaceEntry> = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| format!("reading project folder: {e}"))?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let is_rbxl = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("rbxl"));
        if !is_rbxl {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        if stem.is_empty() || !stem.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(place_id) = stem.parse::<u64>() else {
            continue;
        };
        let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        places.push(PlaceEntry {
            place_id,
            file_name: file_name.to_string(),
        });
    }
    places.sort_by(|a, b| {
        a.place_id
            .cmp(&b.place_id)
            .then_with(|| a.file_name.cmp(&b.file_name))
    });
    // `0123.rbxl` and `123.rbxl` are the same place; keep one.
    places.dedup_by(|a, b| a.place_id == b.place_id);

    // The recorded main scene only counts while its file is still in
    // the folder: if it was removed/renamed externally, fall back to
    // the first remaining place (0 when none) instead of pointing at a
    // missing file. The project file is not rewritten here, so putting
    // the file back restores the recorded main scene on the next scan.
    let main_place_id = std::fs::read(root.join(OFFLINE_PROJECT_FILE))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<ProjectFile>(&bytes).ok())
        .map(|file| file.main_place_id)
        .filter(|id| *id != 0 && places.iter().any(|place| place.place_id == *id))
        .or_else(|| places.first().map(|place| place.place_id))
        .unwrap_or(0);
    Ok(OfflineProject {
        root: root.to_path_buf(),
        places,
        main_place_id,
    })
}

/// Marks `root` as an offline project: creates the folder and its
/// `assets/` folder, records `main_place_id` as the main scene, and
/// returns the scanned project. The caller reloads the project after
/// creation so the studio is working in it.
pub fn save_offline_project(root: &Path, main_place_id: u64) -> Result<OfflineProject, String> {
    std::fs::create_dir_all(offline_project_assets_dir(root))
        .map_err(|e| format!("creating project folder {}: {e}", root.display()))?;
    let text = serde_json::to_string_pretty(&ProjectFile { main_place_id })
        .map_err(|e| format!("project file: {e}"))?;
    std::fs::write(root.join(OFFLINE_PROJECT_FILE), text)
        .map_err(|e| format!("writing {}: {e}", root.join(OFFLINE_PROJECT_FILE).display()))?;
    scan_offline_project(root)
}
