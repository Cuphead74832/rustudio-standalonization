//! Exporting a standalone: pack every place and asset of an offline
//! project (plus the contents folder) into a prebuilt template exe.

use crate::payload::append_payload_to_exe;
use crate::place::transform_place_scripts;
use crate::project::{offline_project_assets_dir, scan_offline_project};
use crate::platforms::assemble_mac_app; // assemble_android_apk scrapped/commented out
use crate::{
    missing_template_error, AndroidSigning, ExportProfile, Payload, PayloadKey, PlaceEntry,
    StandaloneManifest, TargetPlatform, TemplateKind,
};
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
    /// The export session's payload key: the studio generates one fresh
    /// random key per studio start and passes it for every export in
    /// that session; the CLI generates one per invocation. Obfuscation
    /// is mandatory, so `None` generates a fresh key for this export
    /// alone rather than exporting unobfuscated.
    pub session_key: Option<PayloadKey>,
    /// Android signing (this computer's keystore + apksigner).
    /// Required for Android exports, ignored otherwise; `None` on an
    /// Android export is a clear error, never an unsigned APK.
    pub android_signing: Option<AndroidSigning>,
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
        TargetPlatform::Linux | TargetPlatform::Mac => name,
        // The Android container is named by its assembler; this is
        // only the base name.
        TargetPlatform::Android => format!("{name}.apk"),
    }
}

fn write_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("creating {}: {e}", parent.display()))?;
    }
    std::fs::write(path, bytes).map_err(|e| format!("writing {}: {e}", path.display()))
}

/// The data model patch inside a contents folder: the real
/// CoreScripts/CoreGui a client standalone installs at Play, the
/// same file studio Play reads from its install. It rides with the
/// contents (single-file payload or folder `contents/` alike); an
/// export whose contents lack it falls back to the built-in UI, so
/// the exporter warns instead of shipping that silently.
const CORE_PATCH_REL: &str = "ExtraContent/models/DataModelPatch/DataModelPatch.rbxm";

fn contents_has_core_patch(contents: &BTreeMap<String, Vec<u8>>) -> bool {
    contents
        .keys()
        .any(|name| name.eq_ignore_ascii_case(CORE_PATCH_REL))
}

/// Moves `gameasseting/<name>` contents entries into `assets`
/// (existing assets win clashes) and returns the remaining contents.
/// Single-file payloads only: a folder export writes contents first
/// and `contents/gameasseting/` after, which already lands every
/// asset at the path the runtime reads.
fn merge_contents_gameasseting(
    assets: &mut BTreeMap<String, Vec<u8>>,
    contents: BTreeMap<String, Vec<u8>>,
) -> Vec<(String, Vec<u8>)> {
    let mut remaining = Vec::new();
    for (name, bytes) in contents {
        match name.strip_prefix("gameasseting/") {
            Some(asset_name) if !asset_name.is_empty() => {
                assets.entry(asset_name.to_string()).or_insert(bytes);
            }
            _ => remaining.push((name, bytes)),
        }
    }
    remaining
}

/// Runs one export and reports what landed where. See [`ExportRequest`]
/// for the inputs; the layout written is:
///
/// - `<output>/<game name>[.exe]`: the template with the payload appended.
///   Places are always embedded in the payload (bytecode-compiled
///   scripts, obfuscated frame; no opt-outs and no exposed `places/`
///   folder, and embedded places are never written to disk at runtime);
///   assets and contents are embedded only when `profile.single_file`.
/// - `<output>/contents/...` plus `<output>/contents/gameasseting/<asset>`
///   in a folder export; nothing in single-file mode.
/// - `<output>/export-manifest.json`: the manifest, for inspection
///   (folder exports only; single-file writes just the exe).
/// - Mac: `<output>/<game name>.app` (Client-only, always
///   single-file); Android: `<output>/<game name>.apk` (signed with this
///   computer's key). See the `platforms` module for the containers
///   and [`crate::TargetPlatform`] for the rules.
///
/// A profile carrying `embed_places`/`bytecode_scripts`/`obfuscate` as
/// `false` (old `export-profiles.json`, old CLI flags) is ignored: the
/// export proceeds with all three on and reports a warning.
///
/// DataStore savefiles are never copied or packed, in any mode.
pub fn export_standalone(req: &ExportRequest) -> Result<ExportReport, String> {
    let mut enforced_profile = req.profile.clone();
    let protection_overridden = enforced_profile.enforce_mandatory_protection();
    // Platform rules: Mac/Android are Client-only (refused, not
    // coerced) and always single-file (coerced, with a warning).
    enforced_profile
        .platform
        .validate_template(enforced_profile.template)?;
    let single_file_forced = enforced_profile.enforce_platform_rules();
    let profile = &enforced_profile;
    let mut warnings = Vec::new();
    if single_file_forced {
        warnings.push(format!(
            "{} standalones are always single-file; the profile's folder \
             setting was ignored",
            profile.platform.label()
        ));
    }
    if protection_overridden {
        warnings.push(
            "embed_places/bytecode_scripts/obfuscate are mandatory and cannot be \
             turned off; the false value(s) in the profile were ignored"
                .to_string(),
        );
    }
    if !req.template_path.is_file() {
        return Err(format!(
            "{} (looked for {})",
            missing_template_error(profile.platform, profile.template, None),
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
        // Bytecode is mandatory; transform_place_scripts ignores a
        // false argument anyway, pass the enforced value for clarity.
        let bytes = transform_place_scripts(&bytes, true).map_err(|e| {
            format!("place {} ({}): {e}", entry.place_id, path.display())
        })?;
        places.push((entry.clone(), bytes));
    }

    // Main scene always comes from the offline project (Project Tree
    // starred place). Any main_place_id stored in an old profile is
    // ignored; the manifest value is set from the project below.
    let main_place_id = [project_main]
        .into_iter()
        .find(|id| *id != 0 && places.iter().any(|(entry, _)| entry.place_id == *id))
        .unwrap_or_else(|| {
            let first = places[0].0.place_id;
            if project_main != 0 {
                warnings.push(format!(
                    "main place {project_main} is not among the exported places; using {first}"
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

    if profile.template != TemplateKind::Server && !contents_has_core_patch(&contents) {
        warnings.push(format!(
            "contents folder has no {CORE_PATCH_REL}; the standalone will fall back \
             to the built-in UI instead of the real CoreScripts/CoreGui"
        ));
    }

    let places_packed = places.len();
    let mut assets_packed = assets.len();
    let mut manifest_profile = profile.clone();
    manifest_profile.main_place_id = main_place_id;
    let manifest = StandaloneManifest::new(
        manifest_profile,
        places.iter().map(|(entry, _)| entry.clone()).collect(),
        main_place_id,
    );

    std::fs::create_dir_all(&req.output_dir)
        .map_err(|e| format!("creating {}: {e}", req.output_dir.display()))?;

    // Places are always embedded in the payload; there is no exposed
    // places/ folder opt-out anymore (old exports with one still load
    // at runtime, see payload docs).
    let payload_places = places.clone();

    let (payload_assets, payload_contents) = if profile.single_file {
        // A contents folder taken from a folder export carries its
        // game assets under `gameasseting/`; in the payload those
        // must ride as assets, or the runtime serves them as studio
        // contents files and id lookups never reach them. Project
        // assets win name clashes, mirroring the folder export
        // writing `contents/gameasseting/` after the contents.
        let payload_contents = merge_contents_gameasseting(&mut assets, contents);
        assets_packed = assets.len();
        (assets.into_iter().collect::<Vec<_>>(), payload_contents)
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
    // Mac/Android containers: same payload, different wrapper.
    // Both are single-file (enforced above), so assets/contents are
    // already embedded in the payload.
    if profile.platform.forces_single_file() {
        let session_key = req
            .session_key
            .clone()
            .unwrap_or_else(PayloadKey::generate);
        let (exe_path, mut platform_warnings) = match profile.platform {
            TargetPlatform::Mac => assemble_mac_app(
                &req.template_path,
                &req.output_dir,
                profile,
                &payload,
                &session_key,
            )?,
            // Android standalone is scrapped and commented out:
            // TargetPlatform::Android => assemble_android_apk(...)?,
            TargetPlatform::Android => {
                return Err("Android standalone support is scrapped (lack of resources and heavy requirements); export for Windows, Linux or Mac instead".into());
            }
            TargetPlatform::Windows | TargetPlatform::Linux => {
                unreachable!("forces_single_file is Mac/Android only")
            }
        };
        warnings.append(&mut platform_warnings);
        return Ok(ExportReport {
            exe_path,
            places_packed,
            assets_packed,
            single_file: true,
            warnings,
        });
    }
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
    // Obfuscation is mandatory: use the caller's per-studio-start key,
    // or generate a fresh one for this export alone.
    let session_key = Some(
        req.session_key
            .clone()
            .unwrap_or_else(PayloadKey::generate),
    );
    let append_result =
        append_payload_to_exe(template_for_payload, &exe_path, &payload, session_key.as_ref());
    if let Some(path) = &icon_template {
        let _ = std::fs::remove_file(path);
    }
    append_result?;
    // Windows Server standalone: the player template is a GUI-subsystem
    // exe, so a server export opened no terminal and ran invisibly in
    // the background. Patch the PE subsystem to CUI (console) so
    // Windows gives it a console window (or the launching terminal)
    // with visible logs and stdin commands. Client exports keep GUI.
    // Header-only: the icon resource and appended payload are untouched.
    if profile.platform == TargetPlatform::Windows && profile.template == TemplateKind::Server {
        if let Err(e) = patch_pe_subsystem_console(&exe_path) {
            warnings.push(format!(
                "could not set the server exe to console subsystem ({e}); \
                 it will allocate a console at startup instead"
            ));
        }
    }
    // Every Windows export (client and server): reserve a 64 MiB
    // main-thread stack in the PE header. The PE default is 1 MiB,
    // and a host routing a client's teleport reconnect creates the
    // destination place instance (place parse + session start)
    // nested inside its frame tick — on a 1 MiB stack that
    // overflows and the host process just closes, while the client
    // only sees the connection drop. Templates built by the local
    // clang route already reserve this at link time, but templates
    // built natively (MSVC in CI) do not, so the exporter enforces
    // it on the shipped exe whatever route built the template.
    if profile.platform == TargetPlatform::Windows {
        if let Err(e) = patch_pe_stack_reserve(&exe_path, WINDOWS_STACK_RESERVE) {
            warnings.push(format!(
                "could not reserve a large main-thread stack in the exe ({e}); \
                 hosting teleports may crash on Windows"
            ));
        }
    }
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

/// Sets a PE exe's subsystem to `IMAGE_SUBSYSTEM_WINDOWS_CUI` (3, console)
/// in place. Only the two subsystem bytes in the optional header change.
fn patch_pe_subsystem_console(exe: &Path) -> Result<(), String> {
    use std::io::{Read, Seek, SeekFrom, Write};
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(exe)
        .map_err(|e| format!("opening {}: {e}", exe.display()))?;
    let mut dos = [0u8; 0x40];
    file.read_exact(&mut dos)
        .map_err(|e| format!("reading DOS header: {e}"))?;
    if &dos[0..2] != b"MZ" {
        return Err("not a PE executable (no MZ header)".into());
    }
    let pe_offset = u32::from_le_bytes(dos[0x3c..0x40].try_into().unwrap()) as u64;
    // PE signature (4) + COFF header (20) + optional header: the
    // subsystem u16 sits 68 bytes into the optional header in both
    // PE32 (0x10b) and PE32+ (0x20b).
    let mut header = [0u8; 24 + 70];
    file.seek(SeekFrom::Start(pe_offset))
        .map_err(|e| format!("seeking to PE header: {e}"))?;
    file.read_exact(&mut header)
        .map_err(|e| format!("reading PE header: {e}"))?;
    if &header[0..4] != b"PE\0\0" {
        return Err("not a PE executable (no PE signature)".into());
    }
    let optional_magic = u16::from_le_bytes(header[24..26].try_into().unwrap());
    if optional_magic != 0x10b && optional_magic != 0x20b {
        return Err(format!("unknown PE optional header magic {optional_magic:#x}"));
    }
    file.seek(SeekFrom::Start(pe_offset + 24 + 68))
        .map_err(|e| format!("seeking to subsystem field: {e}"))?;
    file.write_all(&3u16.to_le_bytes())
        .map_err(|e| format!("writing subsystem field: {e}"))?;
    Ok(())
}


/// Main-thread stack reserve written into every Windows export.
const WINDOWS_STACK_RESERVE: u64 = 64 * 1024 * 1024;

/// Raises a PE exe's `SizeOfStackReserve` to at least `reserve`
/// bytes in place (never lowers a larger existing reserve). The
/// field sits 72 bytes into the optional header in both PE32
/// (u32) and PE32+ (u64). Header-only: icon resource and appended
/// payload are untouched.
fn patch_pe_stack_reserve(exe: &Path, reserve: u64) -> Result<(), String> {
    use std::io::{Read, Seek, SeekFrom, Write};
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(exe)
        .map_err(|e| format!("opening {}: {e}", exe.display()))?;
    let mut dos = [0u8; 0x40];
    file.read_exact(&mut dos)
        .map_err(|e| format!("reading DOS header: {e}"))?;
    if &dos[0..2] != b"MZ" {
        return Err("not a PE executable (no MZ header)".into());
    }
    let pe_offset = u32::from_le_bytes(dos[0x3c..0x40].try_into().unwrap()) as u64;
    let mut header = [0u8; 24 + 80];
    file.seek(SeekFrom::Start(pe_offset))
        .map_err(|e| format!("seeking to PE header: {e}"))?;
    file.read_exact(&mut header)
        .map_err(|e| format!("reading PE header: {e}"))?;
    if &header[0..4] != b"PE\0\0" {
        return Err("not a PE executable (no PE signature)".into());
    }
    let optional_magic = u16::from_le_bytes(header[24..26].try_into().unwrap());
    let field = pe_offset + 24 + 72;
    match optional_magic {
        0x20b => {
            let current = u64::from_le_bytes(header[24 + 72..24 + 80].try_into().unwrap());
            if current < reserve {
                file.seek(SeekFrom::Start(field))
                    .map_err(|e| format!("seeking to stack reserve field: {e}"))?;
                file.write_all(&reserve.to_le_bytes())
                    .map_err(|e| format!("writing stack reserve field: {e}"))?;
            }
        }
        0x10b => {
            let current =
                u32::from_le_bytes(header[24 + 72..24 + 76].try_into().unwrap()) as u64;
            if current < reserve {
                let value = u32::try_from(reserve)
                    .map_err(|_| "stack reserve does not fit a PE32 header".to_string())?;
                file.seek(SeekFrom::Start(field))
                    .map_err(|e| format!("seeking to stack reserve field: {e}"))?;
                file.write_all(&value.to_le_bytes())
                    .map_err(|e| format!("writing stack reserve field: {e}"))?;
            }
        }
        _ => {
            return Err(format!(
                "unknown PE optional header magic {optional_magic:#x}"
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod subsystem_tests {
    use super::*;

    fn fake_pe(subsystem: u16) -> Vec<u8> {
        let mut bytes = vec![0u8; 0x80 + 24 + 80];
        bytes[0..2].copy_from_slice(b"MZ");
        bytes[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        bytes[0x80..0x84].copy_from_slice(b"PE\0\0");
        bytes[0x80 + 24..0x80 + 26].copy_from_slice(&0x20bu16.to_le_bytes());
        bytes[0x80 + 24 + 68..0x80 + 24 + 70].copy_from_slice(&subsystem.to_le_bytes());
        bytes
    }

    #[test]
    fn patches_gui_subsystem_to_console() {
        let dir = std::env::temp_dir().join(format!("rustudio-subsystem-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("server.exe");
        std::fs::write(&exe, fake_pe(2)).unwrap();
        patch_pe_subsystem_console(&exe).unwrap();
        let bytes = std::fs::read(&exe).unwrap();
        assert_eq!(
            u16::from_le_bytes(bytes[0x80 + 24 + 68..0x80 + 24 + 70].try_into().unwrap()),
            3,
            "subsystem must become CUI (console)"
        );
        // Everything else is untouched.
        let mut expected = fake_pe(2);
        expected[0x80 + 24 + 68] = 3;
        assert_eq!(bytes, expected);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn single_file_contents_gameasseting_becomes_assets() {
        // Contents taken from a folder export: its gameasseting/
        // entries must pack as payload assets (id-addressable at
        // runtime), with project assets winning clashes, and plain
        // contents entries stay contents.
        let mut assets = BTreeMap::from([("999".to_string(), b"project".to_vec())]);
        let contents = BTreeMap::from([
            ("gameasseting/999".to_string(), b"stale".to_vec()),
            ("gameasseting/4242".to_string(), b"bundled".to_vec()),
            ("textures/a.txt".to_string(), b"tex".to_vec()),
        ]);
        let remaining = merge_contents_gameasseting(&mut assets, contents);
        assert_eq!(assets["999"], b"project".to_vec());
        assert_eq!(assets["4242"], b"bundled".to_vec());
        assert_eq!(
            remaining,
            vec![("textures/a.txt".to_string(), b"tex".to_vec())]
        );
    }

    #[test]
    fn core_patch_detection_matches_contents_layout() {
        let with = BTreeMap::from([
            ("content/textures/a.txt".to_string(), Vec::new()),
            (CORE_PATCH_REL.to_string(), vec![1, 2, 3]),
        ]);
        assert!(contents_has_core_patch(&with));
        // Case-insensitive, like the runtime's bundle lookup.
        let lower = BTreeMap::from([(
            "extracontent/models/datamodelpatch/datamodelpatch.rbxm".to_string(),
            Vec::new(),
        )]);
        assert!(contents_has_core_patch(&lower));
        let without = BTreeMap::from([("content/textures/a.txt".to_string(), Vec::new())]);
        assert!(!contents_has_core_patch(&without));
        assert!(!contents_has_core_patch(&BTreeMap::new()));
    }

    #[test]
    fn rejects_non_pe() {
        let dir = std::env::temp_dir().join(format!("rustudio-subsystem-test-bad-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("not-pe.exe");
        std::fs::write(&exe, vec![0u8; 256]).unwrap();
        assert!(patch_pe_subsystem_console(&exe).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn raises_stack_reserve_to_64_mib_and_never_lowers_it() {
        let dir = std::env::temp_dir().join(format!("rustudio-stack-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("client.exe");
        // PE32+ template with the 1 MiB PE-default reserve (what a
        // natively built template ships): a host routing a client
        // teleport reconnect overflows that stack and closes.
        let mut bytes = fake_pe(2);
        bytes[0x80 + 24 + 72..0x80 + 24 + 80]
            .copy_from_slice(&(1024u64 * 1024).to_le_bytes());
        std::fs::write(&exe, &bytes).unwrap();
        patch_pe_stack_reserve(&exe, WINDOWS_STACK_RESERVE).unwrap();
        let out = std::fs::read(&exe).unwrap();
        assert_eq!(
            u64::from_le_bytes(out[0x80 + 24 + 72..0x80 + 24 + 80].try_into().unwrap()),
            WINDOWS_STACK_RESERVE
        );
        // Subsystem and everything else untouched.
        assert_eq!(&out[..0x80 + 24 + 72], &bytes[..0x80 + 24 + 72]);
        // A larger existing reserve is kept.
        let big = WINDOWS_STACK_RESERVE * 2;
        let mut bytes = fake_pe(2);
        bytes[0x80 + 24 + 72..0x80 + 24 + 80].copy_from_slice(&big.to_le_bytes());
        std::fs::write(&exe, &bytes).unwrap();
        patch_pe_stack_reserve(&exe, WINDOWS_STACK_RESERVE).unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), bytes);
        // PE32 (u32 field) is raised too.
        let mut bytes = fake_pe(2);
        bytes[0x80 + 24..0x80 + 26].copy_from_slice(&0x10bu16.to_le_bytes());
        bytes[0x80 + 24 + 72..0x80 + 24 + 76]
            .copy_from_slice(&(1024u32 * 1024).to_le_bytes());
        std::fs::write(&exe, &bytes).unwrap();
        patch_pe_stack_reserve(&exe, WINDOWS_STACK_RESERVE).unwrap();
        let out = std::fs::read(&exe).unwrap();
        assert_eq!(
            u32::from_le_bytes(out[0x80 + 24 + 72..0x80 + 24 + 76].try_into().unwrap()) as u64,
            WINDOWS_STACK_RESERVE
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
