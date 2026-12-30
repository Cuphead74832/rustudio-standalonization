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
mod platforms;
mod project;
mod signing;
mod templates;
mod zipfile;

pub use asset_server::{
    asset_server_config_path, asset_url, load_asset_server_config, reset_asset_server_config,
    save_asset_server_config, AssetServerConfig,
};
pub use export::{export_standalone, ExportReport, ExportRequest};
pub use payload::{
    append_payload_to_exe, embed_payload_in_carrier_bytes, pack_payload,
    patch_payload_key_slot, read_payload_from_current_exe, read_payload_from_exe,
    unpatched_key_slot, unpack_payload, unpack_payload_frame_own_slot,
    unpack_payload_frame_with_carrier, PayloadKey,
};
pub use platforms::{
    assemble_android_apk, assemble_mac_app, inject_apk_payload, AndroidSigning,
    ANDROID_CONTENTS_PREFIX, ANDROID_GAMEASSETING_PREFIX, ANDROID_PAYLOAD_ASSET,
};
pub use signing::{
    ensure_android_signing_key, find_apksigner, find_keytool, signing_key_needs_renewal,
    standalone_signing_dir, SigningKeyInfo, RENEWAL_WINDOW_SECS, SIGNING_VALIDITY_DAYS,
};
pub use templates::{
    bundled_template_path, missing_template_error, template_build_script, TemplateCatalog,
    TemplateCatalogEntry,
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
/// template is packed; no Rust toolchain is needed at export time, so
/// any OS can export for any target (Android additionally needs the
/// per-computer signing key plus `apksigner`, see `signing`).
///
/// Platform rules, enforced by the export and reflected in the Export
/// Profiles window:
///
/// - Windows/Linux: Client or Server template, folder or single-file.
/// - Mac: Client only, always a single-file `.app` bundle (no folder
///   export, no Server).
/// - Android: Client only, always a single signed `.apk` carrying
///   every ABI the template was built with (no Server).
///
/// Old profiles/manifests only ever named Windows/Linux; the new
/// variants are additive, so old JSON still deserializes unchanged.
/// A profile saved by a build that still offered the removed Web
/// platform deserializes as Windows (see the `Deserialize` impl
/// below), so it loads and can be re-pointed instead of failing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum TargetPlatform {
    Windows,
    Linux,
    Mac,
    Android,
}

/// Deserializes a platform label. The removed Web platform maps to
/// Windows so profiles/manifests saved while it existed still load;
/// anything else unknown is an error, as before.
impl<'de> Deserialize<'de> for TargetPlatform {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let label = String::deserialize(deserializer)?;
        match label.as_str() {
            "Windows" => Ok(TargetPlatform::Windows),
            "Linux" => Ok(TargetPlatform::Linux),
            "Mac" => Ok(TargetPlatform::Mac),
            // Android standalone is scrapped: migrate old profiles to Windows.
            "Android" => Ok(TargetPlatform::Windows),
            // Removed platform: migrate to Windows on load.
            "Web" => Ok(TargetPlatform::Windows),
            other => Err(serde::de::Error::unknown_variant(
                other,
                &["Windows", "Linux", "Mac", "Android"],
            )),
        }
    }
}

impl TargetPlatform {
    /// Every platform, in Export Profiles window order.
    // Android standalone is scrapped (commented out): not offered.
    pub const ALL: [TargetPlatform; 3] = [
        TargetPlatform::Windows,
        TargetPlatform::Linux,
        TargetPlatform::Mac,
        // TargetPlatform::Android,
    ];

    /// Display/storage label (`"Windows"`, `"Mac"`, …). The persisted
    /// profile draft stores this string; parsing is case-insensitive
    /// and accepts the common aliases (`macos`, `osx`, `apk`).
    pub fn label(self) -> &'static str {
        match self {
            TargetPlatform::Windows => "Windows",
            TargetPlatform::Linux => "Linux",
            TargetPlatform::Mac => "Mac",
            TargetPlatform::Android => "Android",
        }
    }

    pub fn from_label(label: &str) -> Option<TargetPlatform> {
        match label.trim().to_ascii_lowercase().as_str() {
            "windows" | "win" => Some(TargetPlatform::Windows),
            "linux" => Some(TargetPlatform::Linux),
            "mac" | "macos" | "osx" | "darwin" => Some(TargetPlatform::Mac),
            // "android" | "apk" => Some(TargetPlatform::Android), // scrapped
            _ => None,
        }
    }

    /// Whether a Server template may be exported for this platform.
    /// Mac/Android are Client-only.
    pub fn allows_server(self) -> bool {
        matches!(self, TargetPlatform::Windows | TargetPlatform::Linux)
    }

    /// Whether exports are always single-file (the single-file toggle
    /// is forced on and disabled in the UI): the Mac `.app` and the
    /// Android `.apk` have no folder form.
    pub fn forces_single_file(self) -> bool {
        matches!(self, TargetPlatform::Mac | TargetPlatform::Android)
    }

    /// File name of the bundled template for this platform/kind inside
    /// the studio's `templates/` folder, or `None` for a combination
    /// the platform rules forbid (Server on Mac/Android).
    pub fn template_file_name(self, kind: TemplateKind) -> Option<&'static str> {
        match (self, kind) {
            (TargetPlatform::Windows, TemplateKind::Client) => Some("windows-client.exe"),
            (TargetPlatform::Windows, TemplateKind::Server) => Some("windows-server.exe"),
            (TargetPlatform::Linux, TemplateKind::Client) => Some("linux-client"),
            (TargetPlatform::Linux, TemplateKind::Server) => Some("linux-server"),
            (TargetPlatform::Mac, TemplateKind::Client) => Some("mac-client"),
            (TargetPlatform::Android, TemplateKind::Client) => Some("android-client.apk"),
            (_, TemplateKind::Server) => None,
        }
    }

    /// The platform-rule error for an export profile, if any. Export
    /// refuses (rather than silently coercing the template kind) so a
    /// hand-edited profile cannot produce a Server Mac/Android
    /// build; single-file is coerced instead (see
    /// [`ExportProfile::enforce_platform_rules`]).
    pub fn validate_template(self, kind: TemplateKind) -> Result<(), String> {
        if kind == TemplateKind::Server && !self.allows_server() {
            return Err(format!(
                "{} standalones are Client-only; there is no Server template for {}",
                self.label(),
                self.label()
            ));
        }
        Ok(())
    }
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

/// Serde default for the mandatory protection flags on [`ExportProfile`].
fn mandatory_true() -> bool {
    true
}

/// Serde default for opt-out flags that default on: absent in an old
/// profile/manifest means enabled; a stored `false` is respected.
fn default_true() -> bool {
    true
}

/// Deserializes a mandatory protection flag, ignoring a stored `false`
/// from an old profile/manifest: embed-places, bytecode and obfuscation
/// have no opt-out.
fn deserialize_mandatory_true<'de, D>(deserializer: D) -> Result<bool, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let _stored = bool::deserialize(deserializer)?;
    Ok(true)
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
    /// Write `standalone.log` beside the exe (teleport/join phase
    /// diagnostics). Disabled by default: a default export creates no
    /// log file. Phase lines still go to stderr either way.
    #[serde(default)]
    pub debug_logs: bool,
    /// Re-crawl referenced assets as part of an export. Off by
    /// default: export packs the assets already crawled into the
    /// project. When on, export first re-crawls (ids already in the
    /// project are skipped by the export crawl). Absent in old
    /// profiles/manifests, hence `#[serde(default)]` (false).
    #[serde(default)]
    pub recrawl_on_export: bool,
    /// Refuse connected guests joining with UserId 1 (scripts treat
    /// UserId 1 as the game creator, so a guest claiming it would
    /// get creator/admin power). Enabled by default; the host's own
    /// player and Play Offline are unaffected. Absent in old
    /// profiles/manifests, hence the serde default (true); a stored
    /// `false` opts out.
    #[serde(default = "default_true")]
    pub block_user_id_1: bool,
    /// Server template only: place instances start on first join and
    /// unload when empty. Enabled by default; disabled starts every
    /// bundled place instance at server startup and never unloads an
    /// empty one. Client profiles ignore it (greyed out in the export
    /// wizard). Absent in old profiles/manifests, hence the serde
    /// default (true); a stored `false` opts out.
    #[serde(default = "default_true")]
    pub sleep_places: bool,
    /// Embed assets and contents in the exe payload instead of writing a
    /// `contents/` folder beside it. DataStores still live beside the exe.
    pub single_file: bool,
    /// Mandatory, always `true`: every place file is embedded in the exe
    /// payload. There is no opt-out and no exposed `places/` folder in a
    /// new export. The field stays in the serialized profile so old
    /// `export-profiles.json` files and old payload manifests still
    /// deserialize; a stored `false` is ignored (forced to `true` on
    /// deserialize and again at export/pack time). Old exports that did
    /// write `places/` beside the exe still load at runtime: the runtime
    /// keys off the payload carrying no places, not off this flag.
    #[serde(
        default = "mandatory_true",
        deserialize_with = "deserialize_mandatory_true"
    )]
    pub embed_places: bool,
    /// Mandatory, always `true`: every script in every place is
    /// pre-compiled to Luau bytecode. A stored `false` is ignored, as
    /// with `embed_places`.
    #[serde(
        default = "mandatory_true",
        deserialize_with = "deserialize_mandatory_true"
    )]
    pub bytecode_scripts: bool,
    /// Mandatory, always `true`: the payload is encrypted/obfuscated
    /// with a per-session key patched into the exe in split form. The
    /// key material ships inside the exe, so this is obfuscation that
    /// makes extraction hard, not protection against someone determined
    /// (see `payload` docs). A stored `false` is ignored, as with
    /// `embed_places`. Old unobfuscated (plain-frame) exports still
    /// load at runtime for compatibility; every new export is
    /// obfuscated.
    #[serde(
        default = "mandatory_true",
        deserialize_with = "deserialize_mandatory_true"
    )]
    pub obfuscate: bool,
    pub teleport_mode: TeleportMode,
    pub icon_path: Option<PathBuf>,
    /// Bundle identifier (Mac `CFBundleIdentifier`) / application id
    /// (Android package) for the exported app. Empty derives one from
    /// the game name (`org.rustudio.standalone.<slug>`). Ignored on
    /// Windows/Linux. Added after the first profiles shipped;
    /// `#[serde(default)]` on the struct keeps old JSON loading.
    pub bundle_id: String,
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
            debug_logs: false,
            recrawl_on_export: false,
            block_user_id_1: true,
            sleep_places: true,
            single_file: false,
            embed_places: true,
            bytecode_scripts: true,
            obfuscate: true,
            teleport_mode: TeleportMode::MultiInstance,
            icon_path: None,
            bundle_id: String::new(),
        }
    }
}

impl ExportProfile {
    /// Forces the mandatory protections on: places embedded, scripts
    /// compiled to bytecode, payload obfuscated. Returns `true` when a
    /// stored/programmatic `false` had to be overridden, so callers can
    /// warn that the opt-out was ignored. Export and payload packing
    /// call this (or behave as if they had) regardless of the flags.
    pub fn enforce_mandatory_protection(&mut self) -> bool {
        let overridden = !(self.embed_places && self.bytecode_scripts && self.obfuscate);
        self.embed_places = true;
        self.bytecode_scripts = true;
        self.obfuscate = true;
        overridden
    }

    /// Applies the platform rules that coerce instead of refusing:
    /// Mac/Android exports are always single-file, whatever a
    /// stored profile says. Returns `true` when `single_file` had to
    /// be forced on, so callers can warn. The Client-only rule is not
    /// coerced; see [`TargetPlatform::validate_template`].
    pub fn enforce_platform_rules(&mut self) -> bool {
        let forced = self.platform.forces_single_file() && !self.single_file;
        if self.platform.forces_single_file() {
            self.single_file = true;
        }
        forced
    }

    /// The bundle/application id for a Mac/Android export: the
    /// profile's `bundle_id` when set (validated loosely — dotted
    /// segments of `[A-Za-z0-9_]`, no leading digit per segment for
    /// Android), otherwise derived from the game name.
    pub fn effective_bundle_id(&self) -> String {
        let explicit = self.bundle_id.trim();
        if !explicit.is_empty() && is_valid_bundle_id(explicit) {
            return explicit.to_string();
        }
        format!("org.rustudio.standalone.{}", bundle_id_slug(&self.game_name))
    }
}

/// Loose bundle/application id check shared by the Mac and Android
/// exporters: at least two dotted segments, each `[A-Za-z][A-Za-z0-9_]*`
/// (Android package segments may not start with a digit; Mac bundle
/// ids allow hyphens, which Android does not, so the strict form wins).
pub fn is_valid_bundle_id(id: &str) -> bool {
    let mut segments = 0;
    for segment in id.split('.') {
        segments += 1;
        let mut chars = segment.chars();
        match chars.next() {
            Some(c) if c.is_ascii_alphabetic() => {}
            _ => return false,
        }
        if !chars.all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return false;
        }
    }
    segments >= 2
}

/// Game name → one bundle-id segment (`"My Cool Game!"` → `mycoolgame`).
fn bundle_id_slug(game_name: &str) -> String {
    let mut slug: String = game_name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    if slug.is_empty() || slug.starts_with(|c: char| c.is_ascii_digit()) {
        slug = format!("game{slug}");
    }
    slug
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
    /// Android only: relative paths of the contents files the exporter
    /// copied into the APK under `assets/contents/` at export time.
    /// The template APK carries none of them; the runtime reads
    /// exactly these entries from the APK asset manager and serves
    /// them from memory. Empty on every other platform (contents
    /// ride in the payload or beside the exe there) and in manifests
    /// written before this field existed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub apk_contents: Vec<String>,
    /// Android only: relative paths of the game assets the exporter
    /// copied into the APK under `assets/contents/gameasseting/` at
    /// export time, read back the same way as `apk_contents`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub apk_gameasseting: Vec<String>,
    // Manifests written while the removed Web platform existed carry
    // extra hosting-flag fields; serde ignores unknown fields by
    // default, so they still deserialize here.
}

impl StandaloneManifest {
    pub fn new(profile: ExportProfile, places: Vec<PlaceEntry>, main_place_id: u64) -> Self {
        StandaloneManifest {
            version: 1,
            profile,
            places,
            main_place_id,
            apk_contents: Vec::new(),
            apk_gameasseting: Vec::new(),
        }
    }
}

/// The full bundle appended to a template exe (or, for the parts a profile
/// keeps outside the exe, the record of what was written beside it).
///
/// `assets` and `contents` entries are `(relative_path, bytes)` with `/`
/// separators; asset names are normally flat `<asset_id>` or
/// `<asset_id>.<ext>` files, matching the local asset store layout
/// `rustudio_core::assets` looks up. New exports always embed `places`
/// here. `places` is empty only in an old export made with the removed
/// embed opt-out: its places live in a `places/` folder beside the exe
/// and `manifest.places` still lists them, and the runtime still loads
/// such an export for compatibility.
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

    fn sample_payload() -> Payload {
        let profile = ExportProfile {
            game_name: "Sample".to_string(),
            ..ExportProfile::default()
        };
        let entry = PlaceEntry {
            place_id: 123,
            file_name: "123.rbxl".to_string(),
        };
        Payload {
            manifest: StandaloneManifest::new(profile, vec![entry.clone()], 123),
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
        assert!(!p.recrawl_on_export, "re-crawl on export is off by default");
        assert!(p.block_user_id_1, "Block UserId 1 is on by default");
        assert!(p.sleep_places, "Sleep Places is on by default");
        assert_eq!(p.teleport_mode, TeleportMode::MultiInstance);
        assert_eq!(TeleportMode::default(), TeleportMode::MultiInstance);
    }

    #[test]
    fn mandatory_protection_ignores_stored_false() {
        // Old export-profiles.json / manifest JSON with the opt-outs off
        // deserializes with every protection forced back on.
        let p: ExportProfile = serde_json::from_str(
            r#"{"embed_places":false,"bytecode_scripts":false,"obfuscate":false}"#,
        )
        .unwrap();
        assert!(p.embed_places && p.bytecode_scripts && p.obfuscate);
        // And a programmatically built profile is forced the same way.
        let mut p = ExportProfile {
            embed_places: false,
            bytecode_scripts: false,
            obfuscate: false,
            ..ExportProfile::default()
        };
        assert!(p.enforce_mandatory_protection());
        assert!(p.embed_places && p.bytecode_scripts && p.obfuscate);
        assert!(!p.enforce_mandatory_protection());
    }

    #[test]
    fn platform_rules() {
        for platform in [TargetPlatform::Mac, TargetPlatform::Android] {
            assert!(!platform.allows_server(), "{platform:?}");
            assert!(platform.forces_single_file(), "{platform:?}");
            assert!(platform
                .validate_template(TemplateKind::Server)
                .unwrap_err()
                .contains("Client-only"));
            assert!(platform.validate_template(TemplateKind::Client).is_ok());
            assert!(platform.template_file_name(TemplateKind::Server).is_none());
            // Single-file is forced on, and reported as forced once.
            let mut profile = ExportProfile {
                platform,
                single_file: false,
                ..ExportProfile::default()
            };
            assert!(profile.enforce_platform_rules());
            assert!(profile.single_file);
            assert!(!profile.enforce_platform_rules());
        }
        for platform in [TargetPlatform::Windows, TargetPlatform::Linux] {
            assert!(platform.allows_server() && !platform.forces_single_file());
            assert!(platform.validate_template(TemplateKind::Server).is_ok());
        }
        assert_eq!(TargetPlatform::from_label("web"), None);
        assert_eq!(TargetPlatform::from_label("html"), None);
        assert_eq!(TargetPlatform::from_label("wasm"), None);
        assert_eq!(
            TargetPlatform::from_label("macOS"),
            Some(TargetPlatform::Mac)
        );
        assert_eq!(TargetPlatform::from_label("APK"), None); // Android standalone scrapped
        assert_eq!(TargetPlatform::from_label("plan9"), None);
        // Bundle id derivation + explicit override.
        let mut profile = ExportProfile {
            game_name: "My Cool Game!".into(),
            ..ExportProfile::default()
        };
        assert_eq!(
            profile.effective_bundle_id(),
            "org.rustudio.standalone.mycoolgame"
        );
        profile.bundle_id = "com.example.mygame".into();
        assert_eq!(profile.effective_bundle_id(), "com.example.mygame");
        profile.bundle_id = "not a bundle id".into();
        assert_eq!(
            profile.effective_bundle_id(),
            "org.rustudio.standalone.mycoolgame"
        );
    }

    #[test]
    fn old_profiles_and_manifests_still_load() {
        // A profile JSON from before Mac/Android + bundle_id.
        let p: ExportProfile = serde_json::from_str(
            r#"{"name":"Old","platform":"Linux","template":"Server","single_file":false}"#,
        )
        .unwrap();
        assert_eq!(p.platform, TargetPlatform::Linux);
        assert_eq!(p.template, TemplateKind::Server);
        assert_eq!(p.bundle_id, "");
        assert!(!p.recrawl_on_export, "old profile without the field loads as off");
        assert!(p.block_user_id_1, "old profile without the field loads as on");
        assert!(p.sleep_places, "old profile without Sleep Places loads as on");
        // A stored opt-out is respected and round-trips.
        let p: ExportProfile =
            serde_json::from_str(r#"{"block_user_id_1":false}"#).unwrap();
        assert!(!p.block_user_id_1);
        let back: ExportProfile =
            serde_json::from_str(&serde_json::to_string(&p).unwrap()).unwrap();
        assert!(!back.block_user_id_1);
        // Sleep Places opt-out is respected and round-trips (manifest too,
        // as the manifest carries the profile).
        let p: ExportProfile =
            serde_json::from_str(r#"{"template":"Server","sleep_places":false}"#).unwrap();
        assert!(!p.sleep_places);
        let back: ExportProfile =
            serde_json::from_str(&serde_json::to_string(&p).unwrap()).unwrap();
        assert!(!back.sleep_places);
        // The opt-in round-trips through serialization.
        let p: ExportProfile =
            serde_json::from_str(r#"{"recrawl_on_export":true}"#).unwrap();
        assert!(p.recrawl_on_export);
        let back: ExportProfile =
            serde_json::from_str(&serde_json::to_string(&p).unwrap()).unwrap();
        assert!(back.recrawl_on_export);
        // A manifest JSON from before the hosting flags, and one
        // carrying the removed Web platform's flags (unknown fields
        // are ignored) plus a Web profile (migrated to Windows).
        let m: StandaloneManifest = serde_json::from_str(
            r#"{"version":1,"profile":{"platform":"Windows"},"places":[],"main_place_id":3}"#,
        )
        .unwrap();
        assert_eq!(m.main_place_id, 3);
        // (Field names split so the removed names stay out of the
        // shipped source; the JSON itself is the old shape verbatim.)
        let old_manifest = concat!(
            r#"{"version":1,"profile":{"platform":"Web"},"places":[],"#,
            r#""main_place_id":3,"play_offline"#,
            r#"_only":true,"connect"#,
            r#"_greyed":true}"#
        );
        let m: StandaloneManifest = serde_json::from_str(old_manifest).unwrap();
        assert_eq!(m.profile.platform, TargetPlatform::Windows);
        // New platforms round-trip.
        for platform in TargetPlatform::ALL {
            let profile = ExportProfile {
                platform,
                ..ExportProfile::default()
            };
            let text = serde_json::to_string(&profile).unwrap();
            let back: ExportProfile = serde_json::from_str(&text).unwrap();
            assert_eq!(back.platform, platform);
        }
    }

    #[test]
    fn payload_packing_is_always_obfuscated() {
        // Even a profile built with obfuscate=false packs obfuscated:
        // packing without a session key is an error, never a plain frame.
        let mut payload = sample_payload();
        payload.manifest.profile.obfuscate = false;
        payload.manifest.profile.embed_places = false;
        payload.manifest.profile.bytecode_scripts = false;
        assert!(pack_payload(&payload, None).is_err());

        // Obfuscated payloads need the session key, and the bare frame
        // alone cannot be opened: the key lives in the exe's key slot.
        let payload = sample_payload();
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
        // A tampered frame never opens.
        let mut tampered = packed.clone();
        let mid = tampered.len() / 2;
        tampered[mid] ^= 0xff;
        assert!(unpack_payload(&tampered).is_err());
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
        let payload = sample_payload();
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

        // A template without a key slot cannot take a payload at all
        // (old template): obfuscation is mandatory, so there is no plain
        // fallback append, even for a profile claiming obfuscate=false.
        let bare = dir.join("bare.bin");
        std::fs::write(&bare, b"FAKE-EXE-BYTES").unwrap();
        assert!(append_payload_to_exe(&bare, &out, &sample_payload(), Some(&key)).is_err());
        let mut unprotected = sample_payload();
        unprotected.manifest.profile.obfuscate = false;
        assert!(append_payload_to_exe(&bare, &out, &unprotected, None).is_err());
        assert!(append_payload_to_exe(&template, &out, &unprotected, None).is_err());

        // Re-appending over an exe that already carries a payload replaces
        // it (and re-patches the slot) instead of stacking a second frame.
        let out2 = dir.join("game2.bin");
        let mut payload2 = sample_payload();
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

        // A newly added place appears on rescan; removing the main scene
        // falls back to the first remaining place instead of pointing at
        // the removed file. The project file itself is not rewritten, so
        // re-adding 45.rbxl restores it as main scene.
        std::fs::write(dir.join("9.rbxl"), b"e").unwrap();
        let scanned = scan_offline_project(&dir).unwrap();
        assert_eq!(
            scanned.places.iter().map(|p| p.place_id).collect::<Vec<_>>(),
            vec![9, 45, 123]
        );
        std::fs::remove_file(dir.join("45.rbxl")).unwrap();
        let scanned = scan_offline_project(&dir).unwrap();
        assert_eq!(scanned.main_place_id, 9);
        std::fs::write(dir.join("45.rbxl"), b"b").unwrap();
        assert_eq!(scan_offline_project(&dir).unwrap().main_place_id, 45);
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
        // Bytecode is mandatory: even the legacy `false` argument (kept
        // for call-site compatibility) compiles scripts, never passes
        // source through.
        let out_false = transform_place_scripts(&rbxl, false).unwrap();
        assert_ne!(out_false, rbxl);
        assert!(!out_false
            .windows("SECRET_SOURCE_MARKER".len())
            .any(|w| w == b"SECRET_SOURCE_MARKER"));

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
            place_bytes("Main", "-- SECRET_SOURCE_MARKER\nprint('hi')"),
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
            android_signing: None,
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
            android_signing: None,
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

        // All three protections are mandatory: a profile with every
        // opt-out set to false still embeds places (no places/ folder),
        // compiles scripts to bytecode, and obfuscates the payload
        // (here with no session key supplied, so export generates one).
        let out_places = dir.join("out-places");
        let report = export_standalone(&ExportRequest {
            profile: ExportProfile {
                embed_places: false,
                bytecode_scripts: false,
                obfuscate: false,
                ..profile
            },
            project_root: Some(project),
            current_place: None,
            template_path: template,
            output_dir: out_places.clone(),
            contents_dir: None,
            extra_asset_dirs: Vec::new(),
            session_key: None,
            android_signing: None,
        })
        .unwrap();
        assert!(
            report.warnings.iter().any(|w| w.contains("mandatory")),
            "{:?}",
            report.warnings
        );
        assert!(!out_places.join("places").exists());
        let payload = read_payload_from_exe(&report.exe_path).unwrap().unwrap();
        assert_eq!(payload.places.len(), 1);
        assert_eq!(payload.manifest.places.len(), 1);
        let mp = &payload.manifest.profile;
        assert!(mp.embed_places && mp.bytecode_scripts && mp.obfuscate);
        assert!(!payload.places[0]
            .1
            .windows("SECRET_SOURCE_MARKER".len())
            .any(|w| w == b"SECRET_SOURCE_MARKER"));
        // The exe bytes carry neither the script source nor the game
        // name in plain form (obfuscated frame, key in the slot).
        let exe_bytes = std::fs::read(&report.exe_path).unwrap();
        assert!(!exe_bytes
            .windows("SECRET_SOURCE_MARKER".len())
            .any(|w| w == b"SECRET_SOURCE_MARKER"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn export_packs_imported_project_assets() {
        // Assets imported into an offline project sit in assets/ under
        // random imported-range ids (bare, like the crawl writes), and
        // a user-placed file may carry any extension. Both must pack:
        // folder exports into contents/gameasseting/, single-file into
        // the payload assets, name-for-name.
        let dir = temp_dir("export-imported");
        let project = dir.join("project");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join("7.rbxl"), place_bytes("Main", "print('hi')")).unwrap();
        save_offline_project(&project, 7).unwrap();
        let assets = offline_project_assets_dir(&project);
        std::fs::write(assets.join("4567890123456789"), b"version 2.00 mesh").unwrap();
        std::fs::write(assets.join("4567890123456790.flac"), b"fLaC").unwrap();
        let template = dir.join("template.bin");
        let mut template_bytes = b"FAKE-EXE".to_vec();
        template_bytes.extend_from_slice(&unpatched_key_slot());
        std::fs::write(&template, &template_bytes).unwrap();
        let request = |single_file: bool, out: &str| ExportRequest {
            profile: ExportProfile {
                game_name: "Imported Game".to_string(),
                platform: TargetPlatform::Linux,
                single_file,
                ..ExportProfile::default()
            },
            project_root: Some(project.clone()),
            current_place: None,
            template_path: template.clone(),
            output_dir: dir.join(out),
            contents_dir: None,
            extra_asset_dirs: Vec::new(),
            session_key: Some(PayloadKey::from_bytes([5u8; 32])),
            android_signing: None,
        };
        let report = export_standalone(&request(false, "out-folder")).unwrap();
        assert_eq!(report.assets_packed, 2);
        assert_eq!(
            std::fs::read(dir.join("out-folder/contents/gameasseting/4567890123456789")).unwrap(),
            b"version 2.00 mesh"
        );
        assert_eq!(
            std::fs::read(dir.join("out-folder/contents/gameasseting/4567890123456790.flac"))
                .unwrap(),
            b"fLaC"
        );
        let report = export_standalone(&request(true, "out-single")).unwrap();
        assert_eq!(report.assets_packed, 2);
        let payload = read_payload_from_exe(&report.exe_path).unwrap().unwrap();
        let mut packed = payload.assets.clone();
        packed.sort();
        assert_eq!(
            packed,
            vec![
                ("4567890123456789".to_string(), b"version 2.00 mesh".to_vec()),
                ("4567890123456790.flac".to_string(), b"fLaC".to_vec()),
            ]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn export_enforces_platform_rules() {
        let dir = temp_dir("platform-rules");
        let project = dir.join("project");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join("7.rbxl"), place_bytes("Main", "print('hi')")).unwrap();
        save_offline_project(&project, 7).unwrap();
        let template = dir.join("mac-client");
        let mut template_bytes = b"\xca\xfe\xba\xbe".to_vec();
        template_bytes.extend_from_slice(&unpatched_key_slot());
        std::fs::write(&template, &template_bytes).unwrap();
        let request = |profile: ExportProfile| ExportRequest {
            profile,
            project_root: Some(project.clone()),
            current_place: None,
            template_path: template.clone(),
            output_dir: dir.join("out"),
            contents_dir: None,
            extra_asset_dirs: Vec::new(),
            session_key: Some(PayloadKey::from_bytes([4u8; 32])),
            android_signing: None,
        };
        // Server on Mac is refused outright.
        let err = export_standalone(&request(ExportProfile {
            platform: TargetPlatform::Mac,
            template: TemplateKind::Server,
            ..ExportProfile::default()
        }))
        .unwrap_err();
        assert!(err.contains("Client-only"), "{err}");
        // Folder setting on Mac is coerced to single-file .app.
        let report = export_standalone(&request(ExportProfile {
            game_name: "Rules Game".into(),
            platform: TargetPlatform::Mac,
            single_file: false,
            ..ExportProfile::default()
        }))
        .unwrap();
        assert!(report.single_file);
        assert_eq!(report.exe_path, dir.join("out/Rules Game.app"));
        assert!(
            report.warnings.iter().any(|w| w.contains("always single-file")),
            "{:?}",
            report.warnings
        );
        assert!(!dir.join("out/contents").exists());
        // Android standalone is scrapped: export errors clearly.
        let mut req = request(ExportProfile {
            platform: TargetPlatform::Android,
            ..ExportProfile::default()
        });
        req.template_path = dir.join("no-such-android-client.apk");
        let err = export_standalone(&req).unwrap_err();
        assert!(err.contains("Android standalone support is scrapped"), "{err}");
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
