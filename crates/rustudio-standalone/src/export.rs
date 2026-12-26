//! Exporting a standalone: pack every place and asset of an offline
//! project (plus the contents folder) into a prebuilt template exe.

use crate::payload::append_payload_to_exe;
use crate::place::transform_place_scripts;
use crate::project::{offline_project_assets_dir, scan_offline_project};
use crate::{ExportProfile, Payload, PlaceEntry, StandaloneManifest, TargetPlatform};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Everything one export needs. `project_root` packs the whole offline
/// project (every `.rbxl`, every file in its `assets/` folder, even
/// unreferenced ones a script may load); `current_place` adds (or, alone,
/// is) the place being exported from the editor. At least one of the two
/// must name a place.
#[derive(Debug, Clone)]
pub struct ExportRequest {
    pub profile: ExportProfile,
    pub project_root: Option<PathBuf>,
    pub current_place: Option<(u64, PathBuf)>,
    /// Prebuilt template exe for the profile's platform/template kind.
    pub template_path: PathBuf,
    pub output_dir: PathBuf,
    /// The studio contents folder to ship; `None` ships no contents
    /// (assets still go to `contents/gameasseting/` in a folder export).
    pub contents_dir: Option<PathBuf>,
    /// Extra folders whose files are packed as game assets, after the
    /// project's own `assets/` (which wins name clashes).
    pub extra_asset_dirs: Vec<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportReport {
    pub exe_path: PathBuf,
    pub places_packed: usize,
    pub assets_packed: usize,
    pub single_file: bool,
    pub warnings: Vec<String>,
}

/// DataStore savefile names the engine writes (`universe-<id>.json`,
/// `place-<id>.json`, `local-<hash>.json`, `scratch.json`, and their
/// atomic-write temporaries). A savefile is never bundled into an
/// export: a fresh standalone starts with no savefile, and players'
/// data is not shipped.
fn is_datastore_savefile_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if lower == "scratch.json" || lower.contains(".json.tmp") {
        return true;
    }
    let Some(stem) = lower.strip_suffix(".json") else {
        return false;
    };
    for prefix in ["universe-", "place-"] {
        if let Some(rest) = stem.strip_prefix(prefix) {
            return !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit());
        }
    }
    if let Some(rest) = stem.strip_prefix("local-") {
        return rest.len() == 16 && rest.bytes().all(|b| b.is_ascii_hexdigit());
    }
    false
}

/// Every file under `dir`, as `/`-separated relative paths, sorted.
/// Symlinked folders are not followed (no cycles); symlinked files are
/// read through.
fn walk_files(dir: &Path) -> Result<Vec<(String, PathBuf)>, String> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let entries = std::fs::read_dir(&current)
            .map_err(|e| format!("reading {}: {e}", current.display()))?;
        let mut paths: Vec<PathBuf> = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|e| format!("reading {}: {e}", current.display()))?;
            paths.push(entry.path());
        }
        paths.sort();
        for path in paths {
            let file_type = std::fs::symlink_metadata(&path)
                .map(|metadata| metadata.file_type())
                .ok();
            if file_type.is_some_and(|kind| kind.is_dir()) {
                stack.push(path);
            } else if path.is_file() {
                let relative = path
                    .strip_prefix(dir)
                    .unwrap_or(&path)
                    .components()
                    .map(|component| component.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/");
                out.push((relative, path));
            }
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

/// Reads a folder of asset/content files into name → bytes, skipping
/// DataStore savefiles and (with a warning) names already taken.
fn gather_files(
    dir: &Path,
    into: &mut BTreeMap<String, Vec<u8>>,
    warnings: &mut Vec<String>,
) -> Result<(), String> {
    for (name, path) in walk_files(dir)? {
        let file_name = name.rsplit('/').next().unwrap_or(&name);
        if is_datastore_savefile_name(file_name) {
            warnings.push(format!(
                "skipped DataStore savefile {name} (savefiles are never bundled)"
            ));
            continue;
        }
        if into.contains_key(&name) {
            warnings.push(format!("skipped duplicate asset/content file {name}"));
            continue;
        }
        let bytes =
            std::fs::read(&path).map_err(|e| format!("reading {}: {e}", path.display()))?;
        into.insert(name, bytes);
    }
    Ok(())
}

fn exe_file_name(profile: &ExportProfile) -> String {
    let mut name: String = profile
        .game_name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    name = name.trim().trim_matches('.').trim().to_string();
    if name.is_empty() {
        name = "Game".to_string();
    }
    match profile.platform {
        TargetPlatform::Windows => format!("{name}.exe"),
        TargetPlatform::Linux => name,
    }
}

fn write_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("creating {}: {e}", parent.display()))?;
    }
    std::fs::write(path, bytes).map_err(|e| format!("writing {}: {e}", path.display()))
}

/// Runs one export and reports what landed where. See [`ExportRequest`]
/// for the inputs; the layout written is:
///
/// - `<output>/<game name>[.exe]`: the template with the payload appended
///   (places embedded unless `profile.embed_places` is false; assets and
///   contents embedded only when `profile.single_file`).
/// - `<output>/contents/...` plus `<output>/contents/gameasseting/<asset>`
///   in a folder export; nothing in single-file mode.
/// - `<output>/places/<PlaceId>.rbxl` when places are not embedded.
/// - `<output>/export-manifest.json`: the manifest, for inspection
///   (folder exports only; single-file writes just the exe).
///
/// DataStore savefiles are never copied or packed, in any mode.
pub fn export_standalone(req: &ExportRequest) -> Result<ExportReport, String> {
    let profile = &req.profile;
    let mut warnings = Vec::new();
    if !req.template_path.is_file() {
        return Err(format!(
            "template executable {} does not exist",
            req.template_path.display()
        ));
    }
    // The profile icon rides in the payload (menu + window icon in every
    // mode) and, on Windows, is embedded as the exe's icon resource.
    let icon_bytes: Option<Vec<u8>> = match &profile.icon_path {
        Some(icon) if icon.is_file() => match std::fs::read(icon) {
            Ok(bytes) if !bytes.is_empty() => Some(bytes),
            Ok(_) => {
                warnings.push(format!("icon {} is empty; ignored", icon.display()));
                None
            }
            Err(e) => {
                warnings.push(format!("icon {} could not be read ({e}); ignored", icon.display()));
                None
            }
        },
        Some(icon) => {
            warnings.push(format!("icon {} does not exist; ignored", icon.display()));
            None
        }
        None => None,
    };

    // Places: every .rbxl in the offline project, plus the current place.
    let mut place_files: Vec<(PlaceEntry, PathBuf)> = Vec::new();
    let mut project_main = 0u64;
    if let Some(root) = &req.project_root {
        let project = scan_offline_project(root)?;
        project_main = project.main_place_id;
        for entry in project.places {
            place_files.push((entry.clone(), root.join(&entry.file_name)));
        }
    }
    if let Some((place_id, path)) = &req.current_place {
        if !place_files.iter().any(|(entry, _)| entry.place_id == *place_id) {
            let file_name = path
                .file_name()
                .and_then(|name| name.to_str())
                .map(|name| name.to_string())
                .unwrap_or_else(|| format!("{place_id}.rbxl"));
            place_files.push((
                PlaceEntry {
                    place_id: *place_id,
                    file_name,
                },
                path.clone(),
            ));
        }
    }
    if place_files.is_empty() {
        return Err(
            "nothing to export: no offline project places and no current place".to_string(),
        );
    }

    let mut places: Vec<(PlaceEntry, Vec<u8>)> = Vec::new();
    for (entry, path) in &place_files {
        let bytes =
            std::fs::read(path).map_err(|e| format!("reading {}: {e}", path.display()))?;
        let bytes = transform_place_scripts(&bytes, profile.bytecode_scripts).map_err(|e| {
            format!("place {} ({}): {e}", entry.place_id, path.display())
        })?;
        places.push((entry.clone(), bytes));
    }

    let main_place_id = [profile.main_place_id, project_main]
        .into_iter()
        .find(|id| *id != 0 && places.iter().any(|(entry, _)| entry.place_id == *id))
        .unwrap_or_else(|| {
            let first = places[0].0.place_id;
            if profile.main_place_id != 0 || project_main != 0 {
                warnings.push(format!(
                    "main place {} is not among the exported places; using {first}",
                    if profile.main_place_id != 0 {
                        profile.main_place_id
                    } else {
                        project_main
                    }
                ));
            }
            first
        });

    // Assets: the project's assets/ folder (every file, referenced or
    // not), then any extra folders.
    let mut assets: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    if let Some(root) = &req.project_root {
        let assets_dir = offline_project_assets_dir(root);
        if assets_dir.is_dir() {
            gather_files(&assets_dir, &mut assets, &mut warnings)?;
        }
    }
    for dir in &req.extra_asset_dirs {
        // The wizard also lists the project's own assets/ here; it was
        // already gathered above, so don't warn per duplicate file.
        let is_project_assets = req.project_root.as_ref().is_some_and(|root| {
            let project_assets = offline_project_assets_dir(root);
            dir == &project_assets
                || (dir.canonicalize().ok() == project_assets.canonicalize().ok()
                    && dir.canonicalize().is_ok())
        });
        if is_project_assets {
            continue;
        }
        if dir.is_dir() {
            gather_files(dir, &mut assets, &mut warnings)?;
        } else {
            warnings.push(format!("extra asset folder {} does not exist", dir.display()));
        }
    }

    // Contents: the studio contents folder, minus any savefile that
    // ended up inside it.
    let mut contents: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    if let Some(dir) = &req.contents_dir {
        // Accept either the Studio root (content/ + ExtraContent/ +
        // PlatformContent/) or its content/ subfolder; ship the root.
        let root = if dir.file_name().is_some_and(|n| n == "content")
            && dir.parent().is_some_and(|parent| parent.join("ExtraContent").is_dir())
        {
            dir.parent().unwrap().to_path_buf()
        } else {
            dir.clone()
        };
        if root.is_dir() {
            gather_files(&root, &mut contents, &mut warnings)?;
        } else {
            warnings.push(format!("contents folder {} does not exist", dir.display()));
        }
    }

    let places_packed = places.len();
    let assets_packed = assets.len();
    let mut manifest_profile = profile.clone();
    manifest_profile.main_place_id = main_place_id;
    let manifest = StandaloneManifest {
        version: 1,
        profile: manifest_profile,
        places: places.iter().map(|(entry, _)| entry.clone()).collect(),
        main_place_id,
    };

    std::fs::create_dir_all(&req.output_dir)
        .map_err(|e| format!("creating {}: {e}", req.output_dir.display()))?;

    let payload_places = if profile.embed_places {
        places.clone()
    } else {
        if profile.single_file {
            warnings.push(
                "single_file is on but embed_places is off: places are written to a places/ \
                 folder beside the exe, so the export is not literally one file"
                    .to_string(),
            );
        }
        for (entry, bytes) in &places {
            write_file(&req.output_dir.join("places").join(&entry.file_name), bytes)?;
        }
        Vec::new()
    };

    let (payload_assets, payload_contents) = if profile.single_file {
        (
            assets.into_iter().collect::<Vec<_>>(),
            contents.into_iter().collect::<Vec<_>>(),
        )
    } else {
        let contents_root = req.output_dir.join("contents");
        for (name, bytes) in &contents {
            write_file(&contents_root.join(name), bytes)?;
        }
        let gameasseting = contents_root.join("gameasseting");
        std::fs::create_dir_all(&gameasseting)
            .map_err(|e| format!("creating {}: {e}", gameasseting.display()))?;
        for (name, bytes) in &assets {
            write_file(&gameasseting.join(name), bytes)?;
        }
        (Vec::new(), Vec::new())
    };

    let payload = Payload {
        manifest: manifest.clone(),
        places: payload_places,
        assets: payload_assets,
        contents: payload_contents,
        icon: icon_bytes,
    };
    let exe_path = req.output_dir.join(exe_file_name(profile));
    // Windows: embed the profile icon as the exe's .ico resource before
    // appending the payload (the template ships no resource section).
    let mut icon_template: Option<PathBuf> = None;
    if profile.platform == TargetPlatform::Windows {
        if let Some(icon) = &profile.icon_path {
            if icon.is_file() {
                match embed_windows_icon(&req.template_path, icon, &req.output_dir) {
                    Ok(path) => icon_template = Some(path),
                    Err(e) => warnings.push(format!(
                        "could not embed icon {} into the exe ({e}); template icon kept",
                        icon.display()
                    )),
                }
            }
        }
    }
    let template_for_payload = icon_template.as_deref().unwrap_or(&req.template_path);
    let append_result = append_payload_to_exe(template_for_payload, &exe_path, &payload);
    if let Some(path) = &icon_template {
        let _ = std::fs::remove_file(path);
    }
    append_result?;
    // Runtime DLLs shipped beside the template (mingw libstdc++ etc.)
    // travel with the exported game — except single-file, which must
    // stay one file (current templates link statically and need none).
    if !profile.single_file {
        if let Some(template_dir) = req.template_path.parent() {
        if let Ok(entries) = std::fs::read_dir(template_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("dll")) {
                    if let Some(name) = path.file_name() {
                        let _ = std::fs::copy(&path, req.output_dir.join(name));
                    }
                }
            }
        }
        }
    }

    // Single-file means one file: no sidecar manifest either.
    if !profile.single_file {
        let manifest_text = serde_json::to_string_pretty(&manifest)
        .map_err(|e| format!("export manifest: {e}"))?;
        write_file(
            &req.output_dir.join("export-manifest.json"),
            manifest_text.as_bytes(),
        )?;
    }

    Ok(ExportReport {
        exe_path,
        places_packed,
        assets_packed,
        single_file: profile.single_file,
        warnings,
    })
}

/// Copies the template to a temp file in `out_dir` with `icon` embedded
/// as its main icon resource (RT_GROUP_ICON/RT_ICON, the .ico Windows
/// Explorer shows). Pure-Rust PE editing via editpe; works on templates
/// with no resource section at all.
fn embed_windows_icon(template: &Path, icon: &Path, out_dir: &Path) -> Result<PathBuf, String> {
    let template_str = template.to_str().ok_or("template path is not UTF-8")?;
    let icon_str = icon.to_str().ok_or("icon path is not UTF-8")?;
    let mut image = editpe::Image::parse_file(template_str)
        .map_err(|e| format!("parsing template: {e}"))?;
    let mut resources = image.resource_directory().cloned().unwrap_or_default();
    resources
        .set_main_icon_file(icon_str)
        .map_err(|e| format!("setting icon: {e}"))?;
    image
        .set_resource_directory(resources)
        .map_err(|e| format!("writing resources: {e}"))?;
    std::fs::create_dir_all(out_dir)
        .map_err(|e| format!("creating {}: {e}", out_dir.display()))?;
    let tmp = out_dir.join(".template-with-icon.exe");
    image
        .write_file(tmp.to_str().ok_or("output path is not UTF-8")?)
        .map_err(|e| format!("writing icon template: {e}"))?;
    Ok(tmp)
}
