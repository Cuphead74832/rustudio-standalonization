//! Standalone export core for rustudio: the payload appended to a prebuilt
//! player/server template executable, offline projects, script bytecode
//! transformation, the export itself, and the Asset Server setting.
//!
//! This crate deliberately depends on neither `rustudio-core` nor
//! `rustudio-engine`, so the studio, the player templates and the export
//! wizard can all use it without dependency cycles. The runtime hooks that
//! make a standalone actually load from its bundle live in
//! `rustudio_core::assets` (`set_standalone_offline`,
//! `set_offline_project_assets_dir`, `set_asset_server_prefix`) and in the
//! engine's data domain (`set_datastore_savefile_dir`).

mod asset_server;
mod export;
mod payload;
mod place;
mod project;

pub use asset_server::{
    asset_server_config_path, asset_url, load_asset_server_config, reset_asset_server_config,
    save_asset_server_config, AssetServerConfig,
};
pub use export::{export_standalone, ExportReport, ExportRequest};
pub use payload::{
    append_payload_to_exe, pack_payload, read_payload_from_current_exe, read_payload_from_exe,
    unpatched_key_slot, unpack_payload, PayloadKey,
};
pub use place::transform_place_scripts;
pub use project::{
    is_offline_project, offline_project_assets_dir, save_offline_project, scan_offline_project,
    OfflineProject, OFFLINE_PROJECT_FILE,
};

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// One-time disclaimer shown before the first export profile is created.
/// Exact wording from the standalonization plan; do not reword.
pub const DISCLAIMER_TEXT: &str = "Hello! Just a friendly reminder that these are meant for personal use, while you can share it to your friends and preserve your favorite games or your own work, you cannot publicly distribute standalones, the contents folder will be included and you cannot legally monetize this project or upload to publishing sites. You are responsible for any misuse of this feature outside of personal game preservation.";

/// The disclaimer popup's acknowledgement button. It stays disabled for
/// [`DISCLAIMER_DELAY_SECS`] seconds after the popup appears.
pub const DISCLAIMER_BUTTON: &str =
    "I Acknowledge, i am fully responsible for the use of this export wizard.";

/// How long the disclaimer button stays disabled, in seconds.
pub const DISCLAIMER_DELAY_SECS: u64 = 10;

/// Operating system a standalone export targets. The matching prebuilt
/// template executable is packed; no Rust toolchain is needed at export
/// time, so any OS can export for either target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TargetPlatform {
    Windows,
    Linux,
}

/// Which prebuilt template an export packs into. `Server` is the same
/// runtime as `Client` but starts the game headless with no main menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TemplateKind {
    Client,
    Server,
}

/// How `TeleportService` behaves in a multiplayer standalone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum TeleportMode {
    /// If the host is teleported, everyone teleports; nobody else can use
    /// TeleportService.
    HostTeleportsAll,
    /// The place loads locally for whoever teleported; they temporarily
    /// leave the server scene without a full disconnect.
    LocalTeleport,
    /// The host starts a separate replication instance for the target place
    /// on the same connection/port; empty instances unload. The default,
    /// and the only mode a Server template uses.
    #[default]
    MultiInstance,
}

/// One Godot-like export profile: everything the export wizard asks for.
/// Serialized into the payload manifest and `export-manifest.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExportProfile {
    pub name: String,
    pub platform: TargetPlatform,
    pub template: TemplateKind,
    pub game_name: String,
    pub creator: String,
    /// GameId (universe id) the standalone emulates.
    pub game_id: u64,
    /// PlaceId of the main scene; 0 means "the offline project's main
    /// place" (or the current place for a single-place export).
    pub main_place_id: u64,
    pub default_user_id: i64,
    pub default_username: String,
    pub default_display_name: String,
    /// Whether the standalone's Config screen may change name/display
    /// name/UserId away from the defaults above.
    pub allow_config_identity: bool,
    /// When false, the main menu has no Play/Connect buttons.
    pub allow_multiplayer: bool,
    /// Embed assets and contents in the exe payload instead of writing a
    /// `contents/` folder beside it. DataStores still live beside the exe.
    pub single_file: bool,
    /// Embed every place file in the exe payload. When false, places are
    /// written to a `places/` folder beside the exe instead.
    pub embed_places: bool,
    /// Pre-compile every script in every place to Luau bytecode.
    pub bytecode_scripts: bool,
    /// Encrypt/obfuscate the payload with a per-session key patched
    /// into the exe in split form. The key material ships inside the
    /// exe, so this is obfuscation that makes extraction hard, not
    /// protection against someone determined (see `payload` docs).
    pub obfuscate: bool,
    pub teleport_mode: TeleportMode,
    pub icon_path: Option<PathBuf>,
}

impl Default for ExportProfile {
    fn default() -> Self {
        ExportProfile {
            name: "Default".to_string(),
            platform: TargetPlatform::Windows,
            template: TemplateKind::Client,
            game_name: "Game".to_string(),
            creator: String::new(),
            game_id: 0,
            main_place_id: 0,
            default_user_id: 0,
            default_username: "Player".to_string(),
            default_display_name: "Player".to_string(),
            allow_config_identity: true,
            allow_multiplayer: true,
            single_file: false,
            embed_places: true,
            bytecode_scripts: true,
            obfuscate: true,
            teleport_mode: TeleportMode::MultiInstance,
            icon_path: None,
        }
    }
}

/// One place file in an offline project / standalone: its PlaceId and the
/// file name it is stored under (`<place_id>.rbxl` in a project folder).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaceEntry {
    pub place_id: u64,
    pub file_name: String,
}

/// What a standalone knows about itself before unpacking any place: the
/// profile it was exported with, every place it carries, and which place
/// is the main scene.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StandaloneManifest {
    pub version: u32,
    pub profile: ExportProfile,
    pub places: Vec<PlaceEntry>,
    pub main_place_id: u64,
}

/// The full bundle appended to a template exe (or, for the parts a profile
/// keeps outside the exe, the record of what was written beside it).
///
/// `assets` and `contents` entries are `(relative_path, bytes)` with `/`
/// separators; asset names are normally flat `<asset_id>` or
/// `<asset_id>.<ext>` files, matching the local asset store layout
/// `rustudio_core::assets` looks up. `places` may be empty when
/// `profile.embed_places` is false: the places then live in a `places/`
/// folder beside the exe and `manifest.places` still lists them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Payload {
    pub manifest: StandaloneManifest,
    pub places: Vec<(PlaceEntry, Vec<u8>)>,
    pub assets: Vec<(String, Vec<u8>)>,
    pub contents: Vec<(String, Vec<u8>)>,
    /// The export profile's icon image bytes (png/jpg), for the menu and
    /// the runtime window icon in every export mode. On Windows it is
    /// also embedded as the exe's icon resource.
    pub icon: Option<Vec<u8>>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rustudio-standalone-test-{}-{}-{}",
            tag,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sample_payload(obfuscate: bool) -> Payload {
        let profile = ExportProfile {
            game_name: "Sample".to_string(),
            obfuscate,
            ..ExportProfile::default()
        };
        let entry = PlaceEntry {
            place_id: 123,
            file_name: "123.rbxl".to_string(),
        };
        Payload {
            manifest: StandaloneManifest {
                version: 1,
                profile,
                places: vec![entry.clone()],
                main_place_id: 123,
            },
            places: vec![(entry, b"fake rbxl bytes".to_vec())],
            assets: vec![("456".to_string(), vec![1, 2, 3, 4])],
            contents: vec![("textures/a.txt".to_string(), b"hello".to_vec())],
            icon: Some(vec![9, 8, 7]),
        }
    }

    #[test]
    fn disclaimer_constants_are_exact() {
        assert_eq!(
            DISCLAIMER_TEXT,
            "Hello! Just a friendly reminder that these are meant for personal use, while you can share it to your friends and preserve your favorite games or your own work, you cannot publicly distribute standalones, the contents folder will be included and you cannot legally monetize this project or upload to publishing sites. You are responsible for any misuse of this feature outside of personal game preservation."
        );
        assert_eq!(
            DISCLAIMER_BUTTON,
            "I Acknowledge, i am fully responsible for the use of this export wizard."
        );
        assert_eq!(DISCLAIMER_DELAY_SECS, 10);
    }

    #[test]
    fn profile_defaults() {
        let p = ExportProfile::default();
        assert!(p.embed_places && p.bytecode_scripts && p.obfuscate && p.allow_multiplayer);
        assert_eq!(p.teleport_mode, TeleportMode::MultiInstance);
        assert_eq!(TeleportMode::default(), TeleportMode::MultiInstance);
    }

    #[test]
    fn payload_roundtrip_plain_and_obfuscated() {
        // Plain payloads roundtrip as a bare frame.
        let payload = sample_payload(false);
        let packed = pack_payload(&payload, None).unwrap();
        assert_eq!(unpack_payload(&packed).unwrap(), payload);
        let mut tampered = packed.clone();
        let mid = tampered.len() / 2;
        tampered[mid] ^= 0xff;
        assert!(unpack_payload(&tampered).is_err());

        // Obfuscated payloads need the session key, and the bare frame
        // alone cannot be opened: the key lives in the exe's key slot.
        let payload = sample_payload(true);
        assert!(pack_payload(&payload, None).is_err());
        let key = PayloadKey::from_bytes([7u8; 32]);
        let packed = pack_payload(&payload, Some(&key)).unwrap();
        assert!(unpack_payload(&packed).is_err());
        assert!(!packed.windows(6).any(|w| w == b"Sample"));
        // The same payload under a different session key is different
        // ciphertext, and neither frame contains the key itself.
        let other = PayloadKey::from_bytes([9u8; 32]);
        let packed_other = pack_payload(&payload, Some(&other)).unwrap();
        assert_ne!(packed, packed_other);
        assert!(!packed.windows(32).any(|w| w == [7u8; 32]));
    }

    #[test]
    fn append_and_read_payload_from_exe() {
        let dir = temp_dir("append");
        let template = dir.join("template.bin");
        // A real template carries the (unpatched) key slot in its bytes.
        let mut template_bytes = b"FAKE-EXE-BYTES".to_vec();
        template_bytes.extend_from_slice(&unpatched_key_slot());
        std::fs::write(&template, &template_bytes).unwrap();
        assert_eq!(read_payload_from_exe(&template).unwrap(), None);

        let out = dir.join("game.bin");
        let payload = sample_payload(true);
        let key = PayloadKey::from_bytes([7u8; 32]);
        append_payload_to_exe(&template, &out, &payload, Some(&key)).unwrap();
        assert_eq!(read_payload_from_exe(&out).unwrap(), Some(payload.clone()));
        // unpack_payload also accepts the whole exe, recovering the
        // session key from the patched slot; the key itself is not in
        // the file in plain form.
        let exe_bytes = std::fs::read(&out).unwrap();
        assert!(exe_bytes.starts_with(b"FAKE-EXE-BYTES"));
        assert!(!exe_bytes.windows(32).any(|w| w == [7u8; 32]));
        assert_eq!(unpack_payload(&exe_bytes).unwrap().manifest.main_place_id, 123);

        // A second export under a different session key produces a
        // different exe (patched shares and ciphertext) that still opens.
        let out_other = dir.join("game-other.bin");
        let other_key = PayloadKey::from_bytes([9u8; 32]);
        append_payload_to_exe(&template, &out_other, &payload, Some(&other_key)).unwrap();
        assert_ne!(std::fs::read(&out_other).unwrap(), exe_bytes);
        assert_eq!(read_payload_from_exe(&out_other).unwrap(), Some(payload));

        // A template without a key slot cannot take an obfuscated
        // payload (old template), but a plain one still appends.
        let bare = dir.join("bare.bin");
        std::fs::write(&bare, b"FAKE-EXE-BYTES").unwrap();
        assert!(append_payload_to_exe(&bare, &out, &sample_payload(true), Some(&key)).is_err());
        append_payload_to_exe(&bare, &out, &sample_payload(false), None).unwrap();

        // Re-appending over an exe that already carries a payload replaces
        // it (and re-patches the slot) instead of stacking a second frame.
        let out2 = dir.join("game2.bin");
        let mut payload2 = sample_payload(true);
        payload2.manifest.profile.game_name = "Other".to_string();
        append_payload_to_exe(&out_other, &out2, &payload2, Some(&key)).unwrap();
        assert_eq!(read_payload_from_exe(&out2).unwrap(), Some(payload2));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scan_and_save_offline_project() {
        let dir = temp_dir("project");
        std::fs::write(dir.join("123.rbxl"), b"a").unwrap();
        std::fs::write(dir.join("45.rbxl"), b"b").unwrap();
        std::fs::write(dir.join("notes.txt"), b"c").unwrap();
        std::fs::write(dir.join("abc.rbxl"), b"d").unwrap();
        assert!(!is_offline_project(&dir));

        let saved = save_offline_project(&dir, 45).unwrap();
        assert!(is_offline_project(&dir));
        assert!(offline_project_assets_dir(&dir).is_dir());
        assert_eq!(saved.main_place_id, 45);
        assert_eq!(
            saved.places.iter().map(|p| p.place_id).collect::<Vec<_>>(),
            vec![45, 123]
        );

        let scanned = scan_offline_project(&dir).unwrap();
        assert_eq!(scanned, saved);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn place_bytes(script_name: &str, source: &str) -> Vec<u8> {
        use rbx_dom_weak::{InstanceBuilder, WeakDom};
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let sss = dom.insert(
            dom.root_ref(),
            InstanceBuilder::new("ServerScriptService").with_name("ServerScriptService"),
        );
        dom.insert(
            sss,
            InstanceBuilder::new("Script")
                .with_name(script_name)
                .with_property("Source", source.to_string()),
        );
        let mut bytes = Vec::new();
        rbx_binary::to_writer(&mut bytes, &dom, dom.root().children()).unwrap();
        bytes
    }

    #[test]
    fn transform_place_scripts_to_bytecode() {
        let rbxl = place_bytes("Main", "-- SECRET_SOURCE_MARKER\nlocal x = 1\nreturn x\n");
        // Bytecode off: bytes pass through untouched.
        assert_eq!(transform_place_scripts(&rbxl, false).unwrap(), rbxl);

        let out = transform_place_scripts(&rbxl, true).unwrap();
        assert_ne!(out, rbxl);
        assert!(!out
            .windows("SECRET_SOURCE_MARKER".len())
            .any(|w| w == b"SECRET_SOURCE_MARKER"));
        // The result still parses as a place.
        rbx_binary::from_reader(&out[..]).unwrap();

        // Compile failures name the script.
        let broken = place_bytes("Broken", "local =");
        let err = transform_place_scripts(&broken, true).unwrap_err();
        assert!(err.contains("Broken"), "{err}");
    }

    #[test]
    fn export_standalone_folder_and_single_file() {
        let dir = temp_dir("export");
        let project = dir.join("project");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(
            project.join("7.rbxl"),
            place_bytes("Main", "print('hi')"),
        )
        .unwrap();
        save_offline_project(&project, 7).unwrap();
        std::fs::write(offline_project_assets_dir(&project).join("999"), b"asset-bytes").unwrap();
        // A DataStore savefile in the project folder must never be packed.
        std::fs::write(project.join("universe-7.json"), b"{}").unwrap();

        let contents = dir.join("contents-src");
        std::fs::create_dir_all(contents.join("textures")).unwrap();
        std::fs::write(contents.join("textures/a.txt"), b"tex").unwrap();
        std::fs::write(contents.join("place-7.json"), b"{}").unwrap();

        let template = dir.join("template.bin");
        let mut template_bytes = b"FAKE-EXE".to_vec();
        template_bytes.extend_from_slice(&unpatched_key_slot());
        std::fs::write(&template, &template_bytes).unwrap();

        // Folder export: contents/ + contents/gameasseting/ beside the exe.
        let out_dir = dir.join("out-folder");
        let profile = ExportProfile {
            game_name: "My Game".to_string(),
            platform: TargetPlatform::Windows,
            ..ExportProfile::default()
        };
        let report = export_standalone(&ExportRequest {
            profile: profile.clone(),
            project_root: Some(project.clone()),
            current_place: None,
            template_path: template.clone(),
            output_dir: out_dir.clone(),
            contents_dir: Some(contents.clone()),
            extra_asset_dirs: Vec::new(),
            session_key: Some(PayloadKey::from_bytes([3u8; 32])),
        })
        .unwrap();
        assert_eq!(report.exe_path, out_dir.join("My Game.exe"));
        assert_eq!(report.places_packed, 1);
        assert_eq!(report.assets_packed, 1);
        assert!(!report.single_file);
        let payload = read_payload_from_exe(&report.exe_path).unwrap().unwrap();
        assert_eq!(payload.places.len(), 1);
        assert!(payload.assets.is_empty() && payload.contents.is_empty());
        assert_eq!(payload.manifest.main_place_id, 7);
        assert_eq!(
            std::fs::read(out_dir.join("contents/gameasseting/999")).unwrap(),
            b"asset-bytes"
        );
        assert!(out_dir.join("contents/textures/a.txt").is_file());
        assert!(!out_dir.join("contents/place-7.json").exists());
        assert!(out_dir.join("export-manifest.json").is_file());

        // Single-file export: assets and contents ride in the payload.
        let out_single = dir.join("out-single");
        let report = export_standalone(&ExportRequest {
            profile: ExportProfile {
                single_file: true,
                platform: TargetPlatform::Linux,
                ..profile.clone()
            },
            project_root: Some(project.clone()),
            current_place: None,
            template_path: template.clone(),
            output_dir: out_single.clone(),
            contents_dir: Some(contents.clone()),
            extra_asset_dirs: Vec::new(),
            session_key: Some(PayloadKey::from_bytes([3u8; 32])),
        })
        .unwrap();
        assert_eq!(report.exe_path, out_single.join("My Game"));
        assert!(report.single_file);
        assert!(!out_single.join("contents").exists());
        assert!(
            !out_single.join("export-manifest.json").exists(),
            "single-file writes just the exe"
        );
        let payload = read_payload_from_exe(&report.exe_path).unwrap().unwrap();
        assert_eq!(payload.assets.len(), 1);
        assert_eq!(payload.contents.len(), 1);
        assert_eq!(payload.contents[0].0, "textures/a.txt");

        // embed_places off: places land in a places/ folder, payload empty.
        let out_places = dir.join("out-places");
        let report = export_standalone(&ExportRequest {
            profile: ExportProfile {
                embed_places: false,
                ..profile
            },
            project_root: Some(project),
            current_place: None,
            template_path: template,
            output_dir: out_places.clone(),
            contents_dir: None,
            extra_asset_dirs: Vec::new(),
            session_key: Some(PayloadKey::from_bytes([3u8; 32])),
        })
        .unwrap();
        let payload = read_payload_from_exe(&report.exe_path).unwrap().unwrap();
        assert!(payload.places.is_empty());
        assert_eq!(payload.manifest.places.len(), 1);
        assert!(out_places.join("places/7.rbxl").is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn asset_url_appends_id() {
        assert_eq!(
            asset_url("http://localhost:8000/v1/asset?id=", 42),
            "http://localhost:8000/v1/asset?id=42"
        );
    }

    #[test]
    fn asset_server_config_roundtrip() {
        let dir = temp_dir("asset-server");
        let path = dir.join("asset-server.json");
        assert_eq!(
            asset_server::load_from(&path),
            AssetServerConfig { prefix: None }
        );
        let config = AssetServerConfig {
            prefix: Some("http://localhost:8000/v1/asset?id=".to_string()),
        };
        asset_server::save_to(&path, &config).unwrap();
        assert_eq!(asset_server::load_from(&path), config);
        // Blank prefixes normalize back to official delivery.
        asset_server::save_to(
            &path,
            &AssetServerConfig {
                prefix: Some("  ".to_string()),
            },
        )
        .unwrap();
        assert_eq!(asset_server::load_from(&path).prefix, None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
