//! Standalonization UI (Slice B): Asset Server setting, Offline Projects,
//! the Godot-like Export Profiles window with its one-time disclaimer, the
//! Project Tree panel (replacing the Rojo/Argon File Sync tab), and Local
//! Team Create (host/join over plain TCP, replacing official Team Create).
//!
//! The heavy lifting lives in `rustudio-standalone` (payload/export core,
//! built in parallel); this module is only studio UI + wiring. Account
//! login/token UI is untouched: it is still needed for official asset
//! delivery. Publish/Save-to-Roblox entry points are removed in the menus
//! and gated in `studio_actions.rs`.
//!
//! Local Team Create note: the existing collaboration stack
//! (`collaborate_ui.rs`, `live_sync.rs`, `join_ui.rs`, `rustudio-net`) speaks
//! Roblox's official Team Create QUIC protocol to Roblox servers; there is
//! no local-server path in it to reuse. So this implements a small TCP
//! session instead: the host listens, joiners connect to `ip:port`, the host
//! sends the current place bytes, and afterwards every side broadcasts the
//! whole place (debounced) whenever its document changes; receivers replace
//! their document. That is whole-place sync, not per-instance replication:
//! simultaneous edits are last-writer-wins and there are no collaborator
//! cursors/selections/presence. See the delivery report.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime};

use rustudio_standalone::{
    bundled_template_path, ensure_android_signing_key, export_standalone, is_offline_project,
    load_asset_server_config, reset_asset_server_config, save_asset_server_config,
    save_offline_project, scan_offline_project, standalone_signing_dir, AndroidSigning,
    AssetServerConfig, ExportProfile, ExportRequest, OfflineProject, PayloadKey,
    TargetPlatform, TeleportMode, TemplateKind, DISCLAIMER_BUTTON, DISCLAIMER_DELAY_SECS,
    DISCLAIMER_TEXT,
};

/// Studio-start hook (called once from `RustudioApp::new`): make sure
/// this computer's Android signing key exists and is outside its
/// renewal window, generating/renewing it in the background so
/// startup never waits on `keytool`. The key is per-computer and
/// never shared; a missing JDK only surfaces when an Android export
/// is attempted (the export re-checks and errors clearly there).
pub fn ensure_signing_keys_on_startup() {
    // Android standalone is scrapped and commented out: no signing
    // key is generated or renewed on studio startup anymore.
}

/// The payload obfuscation key for this studio session: generated fresh
/// on first use after each studio start, shared by every export in the
/// session, never persisted. Exports from a later studio start use a
/// different key, so their ciphertext differs even for the same game.
fn session_payload_key() -> PayloadKey {
    static SESSION_KEY: std::sync::OnceLock<PayloadKey> = std::sync::OnceLock::new();
    SESSION_KEY.get_or_init(PayloadKey::generate).clone()
}
use serde::{Deserialize, Serialize};

use crate::app::Editor;

#[cfg(any(target_os = "ios", target_os = "android"))]
use rustudio_core::ios_dialog as rfd;

/// The official asset-delivery prefix shown when no custom Asset Server is
/// configured (asset requests append just the asset id).
pub const DEFAULT_ASSET_SERVER_PREFIX: &str = "https://assetdelivery.roblox.com/v1/asset/?id=";

fn config_file() -> PathBuf {
    rustudio_core::paths::config()
        .join("rustudio")
        .join("standalone-export.json")
}

/// One export profile as edited in the window. Persisted as JSON in the
/// offline project (`export-profiles.json` in its root), never in the
/// studio's own config; converted to `rustudio_standalone::ExportProfile`
/// on export.
#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ProfileDraft {
    pub name: String,
    pub game_name: String,
    pub creator: String,
    pub game_id: String,
    pub default_user_id: String,
    pub default_username: String,
    pub default_display_name: String,
    pub icon_path: String,
    /// "Windows" | "Linux" | "Mac" | "Android" (a stored "Web"
    /// from before that platform was removed migrates to "Windows"
    /// on load; see `enforce_mandatory_protection`)
    pub platform: String,
    /// Bundle/application id for Mac/Android; blank derives one from
    /// the game name. Absent in old export-profiles.json (serde
    /// default on the struct).
    pub bundle_id: String,
    /// "Client" | "Server"
    pub template: String,
    pub allow_multiplayer: bool,
    pub single_file: bool,
    /// Mandatory protections, always `true`, with no checkboxes in the
    /// Export Profiles window. Kept in the persisted draft so an old
    /// `export-profiles.json` still loads; a stored `false` is forced
    /// back to `true` on load and the file is migrated (rewritten) —
    /// see `enforce_mandatory_protection`.
    pub embed_places: bool,
    pub bytecode_scripts: bool,
    pub obfuscate: bool,
    pub allow_config_identity: bool,
    /// "Debug logs" checkbox; off unless the profile opts in.
    pub debug_logs: bool,
    /// "Re-crawl on export" checkbox; off by default (serde default
    /// on the struct, so old profiles load with it off). Off: export
    /// packs the assets already crawled into the project. On: export
    /// re-crawls first, as it always used to.
    pub recrawl_on_export: bool,
    /// "Block UserId 1" checkbox; on by default (the struct's serde
    /// default fills it from `Default`, so old profiles load with
    /// it on). Guests joining with UserId 1 are refused; the host
    /// is unaffected.
    pub block_user_id_1: bool,
    /// "Sleep Places" checkbox; on by default (the struct's serde
    /// default fills it from `Default`, so old profiles load with
    /// it on). Server profiles only; greyed out on Client.
    pub sleep_places: bool,
    /// "MultiInstance" (default) | "HostTeleportsAll" | "LocalTeleport"
    pub teleport_mode: String,
    pub template_path: String,
    pub output_dir: String,
    pub contents_dir: String,
}

impl Default for ProfileDraft {
    fn default() -> Self {
        Self {
            name: "Windows Client".into(),
            game_name: String::new(),
            creator: String::new(),
            game_id: String::new(),
            default_user_id: String::new(),
            default_username: String::new(),
            default_display_name: String::new(),
            icon_path: String::new(),
            platform: "Windows".into(),
            bundle_id: String::new(),
            template: "Client".into(),
            allow_multiplayer: true,
            single_file: false,
            embed_places: true,
            bytecode_scripts: true,
            obfuscate: true,
            allow_config_identity: true,
            debug_logs: false,
            recrawl_on_export: false,
            block_user_id_1: true,
            sleep_places: true,
            teleport_mode: "MultiInstance".into(),
            template_path: String::new(),
            output_dir: String::new(),
            contents_dir: String::new(),
        }
    }
}

/// Whether a stored platform label names the removed Web platform.
fn is_removed_web_platform(label: &str) -> bool {
    matches!(
        label.trim().to_ascii_lowercase().as_str(),
        "web" | "html" | "wasm"
    )
}

impl ProfileDraft {
    /// Forces the mandatory protections on. Returns `true` when a
    /// stored `false` (old `export-profiles.json`) had to be overridden,
    /// so the caller can rewrite/migrate the file.
    fn enforce_mandatory_protection(&mut self) -> bool {
        let mut overridden = !(self.embed_places && self.bytecode_scripts && self.obfuscate);
        self.embed_places = true;
        self.bytecode_scripts = true;
        self.obfuscate = true;
        // The removed Web platform: a stored "Web"/"html"/"wasm"
        // profile migrates explicitly to Windows (never silently
        // kept), its stale Web template path is cleared so the
        // bundled Windows template is used, and the caller marks
        // the file dirty / surfaces a notice. Any other unknown
        // label (hand-edited typo) migrates the same way.
        if is_removed_web_platform(&self.platform) {
            self.platform = TargetPlatform::Windows.label().into();
            if self.template_path.contains(concat!("web", "-client")) {
                self.template_path.clear();
            }
            overridden = true;
        }
        // Platform rules: Mac/Android are Client-only and always
        // single-file, whatever a stored/hand-edited profile says.
        let platform = match TargetPlatform::from_label(&self.platform) {
            Some(platform) => platform,
            None => {
                self.platform = TargetPlatform::Windows.label().into();
                overridden = true;
                TargetPlatform::Windows
            }
        };
        if !platform.allows_server() && self.template == "Server" {
            self.template = "Client".into();
            overridden = true;
        }
        if platform.forces_single_file() && !self.single_file {
            self.single_file = true;
            overridden = true;
        }
        overridden
    }

    fn platform(&self) -> TargetPlatform {
        TargetPlatform::from_label(&self.platform).unwrap_or(TargetPlatform::Windows)
    }

    fn id(s: &str) -> u64 {
        s.trim().parse().unwrap_or(0)
    }

    fn to_export_profile(&self) -> ExportProfile {
        ExportProfile {
            name: self.name.clone(),
            game_name: self.game_name.clone(),
            creator: self.creator.clone(),
            game_id: Self::id(&self.game_id),
            // Main scene always comes from the offline project
            // (Project Tree starred place); no profile override.
            main_place_id: 0,
            default_user_id: self.default_user_id.trim().parse().unwrap_or(0),
            default_username: self.default_username.clone(),
            default_display_name: self.default_display_name.clone(),
            icon_path: (!self.icon_path.trim().is_empty())
                .then(|| PathBuf::from(self.icon_path.trim())),
            platform: self.platform(),
            template: if self.template == "Server" && self.platform().allows_server() {
                TemplateKind::Server
            } else {
                TemplateKind::Client
            },
            allow_multiplayer: self.allow_multiplayer,
            // Mac/Android are always single-file.
            single_file: self.single_file || self.platform().forces_single_file(),
            bundle_id: self.bundle_id.clone(),
            // Mandatory, no opt-outs (the draft fields are forced true
            // on load; hardcode here too so export can never see false).
            embed_places: true,
            bytecode_scripts: true,
            obfuscate: true,
            allow_config_identity: self.allow_config_identity,
            debug_logs: self.debug_logs,
            recrawl_on_export: self.recrawl_on_export,
            block_user_id_1: self.block_user_id_1,
            sleep_places: self.sleep_places,
            teleport_mode: match self.teleport_mode.as_str() {
                "HostTeleportsAll" => TeleportMode::HostTeleportsAll,
                "LocalTeleport" => TeleportMode::LocalTeleport,
                _ => TeleportMode::MultiInstance,
            },
            ..Default::default()
        }
    }
}

/// Export profiles as stored in the offline project folder.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Persisted {
    profiles: Vec<ProfileDraft>,
    selected: usize,
}

/// The only standalone state the studio itself keeps: whether the
/// one-time export disclaimer was acknowledged.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct DisclaimerPersisted {
    disclaimer_acknowledged: bool,
}

/// Where an offline project keeps its export profiles.
fn project_profiles_file(root: &Path) -> PathBuf {
    root.join("export-profiles.json")
}

/// The Studio contents root to ship in an export: the folder holding
/// `content/`, `ExtraContent/` and `PlatformContent/` (not `content/`
/// itself, which is what `assets::content_dir` returns).
fn studio_contents_root() -> Option<PathBuf> {
    if let Some(dir) = rustudio_core::default_scripts::studio_dir() {
        if dir.join("content").is_dir() {
            return Some(dir);
        }
    }
    let content = rustudio_core::assets::content_dir();
    if let Some(parent) = content.parent() {
        if parent.join("ExtraContent").is_dir() && content.is_dir() {
            return Some(parent.to_path_buf());
        }
    }
    content.is_dir().then_some(content)
}

enum TeamMsg {
    Status(String),
    Place { from: String, name: String, bytes: Vec<u8> },
    Error(String),
}

struct TeamSession {
    rx: Receiver<TeamMsg>,
    stop: Arc<AtomicBool>,
    /// Writers to every connected peer (host: all joiners; joiner: the host).
    writers: Arc<Mutex<Vec<TcpStream>>>,
    label: String,
    hosting: bool,
}

/// On-disk fingerprint of the open offline project at the last scan,
/// for the window-refocus rescan: place files (id, name, size, mtime),
/// top-level `assets/` entries (name, size, mtime; the project asset
/// store is flat), the `export-profiles.json` content hash, and the
/// main scene. Compared against a fresh scan when the studio window
/// regains focus so places/assets/profiles added, removed or changed
/// externally show up without a restart.
#[derive(Clone, PartialEq)]
struct ProjectSnapshot {
    root: PathBuf,
    places: Vec<(u64, String, u64, Option<SystemTime>)>,
    assets: Vec<(String, u64, Option<SystemTime>)>,
    profiles_hash: Option<u64>,
    main_place_id: u64,
}

fn file_stamp(path: &Path) -> (u64, Option<SystemTime>) {
    match std::fs::metadata(path) {
        Ok(m) => (m.len(), m.modified().ok()),
        Err(_) => (0, None),
    }
}

fn snapshot_project(proj: &OfflineProject) -> ProjectSnapshot {
    let places = proj
        .places
        .iter()
        .map(|entry| {
            let (len, mtime) = file_stamp(&proj.root.join(&entry.file_name));
            (entry.place_id, entry.file_name.clone(), len, mtime)
        })
        .collect();
    let mut assets: Vec<(String, u64, Option<SystemTime>)> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(proj.root.join("assets")) {
        for entry in entries.flatten() {
            if entry.path().is_file() {
                let (len, mtime) = file_stamp(&entry.path());
                assets.push((entry.file_name().to_string_lossy().into_owned(), len, mtime));
            }
        }
    }
    assets.sort();
    let profiles_hash = std::fs::read(project_profiles_file(&proj.root))
        .ok()
        .map(|bytes| hash_bytes(&bytes));
    ProjectSnapshot {
        root: proj.root.clone(),
        places,
        assets,
        profiles_hash,
        main_place_id: proj.main_place_id,
    }
}

pub struct StandaloneUi {
    // Asset Server popup
    pub asset_open: bool,
    asset_text: String,
    asset_applied: bool,
    // Export profiles window + disclaimer
    pub export_open: bool,
    disclaimer_open: bool,
    disclaimer_started: Option<Instant>,
    profiles: Vec<ProfileDraft>,
    selected: usize,
    disclaimer_acknowledged: bool,
    disclaimer_loaded: bool,
    /// Project root the in-memory profiles belong to.
    profiles_project: Option<PathBuf>,
    export_rx: Option<Receiver<Result<String, String>>>,
    /// True only while an export's re-crawl phase is actually
    /// running (profile opted in and there are ids to crawl); the
    /// export thread clears it before packing. Drives the busy
    /// label: crawling text only then, "Exporting your game!"
    /// otherwise.
    export_crawling: Arc<AtomicBool>,
    crawl_rx: Option<Receiver<String>>,
    notice: Option<String>,
    // Offline project of the open place, if any
    pub offline: Option<OfflineProject>,
    offline_checked_path: Option<PathBuf>,
    // Window-refocus project rescan: last known OS focus of the main
    // studio window, when the last focus rescan ran (debounce), and the
    // project fingerprint it compares against.
    window_focused: bool,
    last_focus_rescan: Option<Instant>,
    project_snapshot: Option<ProjectSnapshot>,
    // Local Team Create
    pub local_open: bool,
    host_port: String,
    join_addr: String,
    team: Option<TeamSession>,
    team_status: String,
    last_sent_hash: u64,
    last_seen_revision: u64,
    dirty_since: Option<Instant>,
}

impl Default for StandaloneUi {
    fn default() -> Self {
        Self {
            asset_open: false,
            asset_text: String::new(),
            asset_applied: false,
            export_open: false,
            disclaimer_open: false,
            disclaimer_started: None,
            profiles: Vec::new(),
            selected: 0,
            disclaimer_acknowledged: false,
            disclaimer_loaded: false,
            profiles_project: None,
            export_rx: None,
            export_crawling: Arc::new(AtomicBool::new(false)),
            crawl_rx: None,
            notice: None,
            offline: None,
            offline_checked_path: None,
            // Assume focused at startup: the project (if any) was just
            // scanned on open, so no initial rescan is needed. A window
            // that starts unfocused still registers the later gain
            // (true -> false -> true, plus the WindowFocused event).
            window_focused: true,
            last_focus_rescan: None,
            project_snapshot: None,
            local_open: false,
            host_port: "53641".into(),
            join_addr: String::new(),
            team: None,
            team_status: String::new(),
            last_sent_hash: 0,
            last_seen_revision: 0,
            dirty_since: None,
        }
    }
}

impl StandaloneUi {
    /// Loads the disclaimer flag (studio config) and, when the open
    /// offline project changed, that project's export profiles from
    /// `<project>/export-profiles.json`. Profiles are never read from
    /// or written to the studio's own config.
    fn ensure_loaded(&mut self, project_root: Option<&Path>) {
        if !self.disclaimer_loaded {
            self.disclaimer_loaded = true;
            if let Ok(text) = std::fs::read_to_string(config_file()) {
                if let Ok(p) = serde_json::from_str::<DisclaimerPersisted>(&text) {
                    self.disclaimer_acknowledged = p.disclaimer_acknowledged;
                }
            }
        }
        let root = project_root.map(|p| p.to_path_buf());
        if self.profiles_project != root {
            self.profiles_project = root.clone();
            self.profiles = Vec::new();
            self.selected = 0;
            if let Some(root) = &root {
                if let Ok(text) = std::fs::read_to_string(project_profiles_file(root)) {
                    if let Ok(p) = serde_json::from_str::<Persisted>(&text) {
                        self.profiles = p.profiles;
                        self.selected = p.selected;
                    }
                }
            }
            if self.profiles.is_empty() {
                self.profiles.push(ProfileDraft::default());
            }
            self.selected = self.selected.min(self.profiles.len() - 1);
            // Migration: an old export-profiles.json may carry the
            // removed embed/bytecode/obfuscate opt-outs as false. Force
            // them on and rewrite the file so the stored profiles match
            // what export will actually do.
            let mut migrated = false;
            let mut web_migrated = false;
            for p in &mut self.profiles {
                web_migrated |= is_removed_web_platform(&p.platform);
                migrated |= p.enforce_mandatory_protection();
            }
            if web_migrated {
                self.notice = Some(
                    "The Web export platform was removed; profile(s) that used it \
                     were migrated to Windows. Pick another platform if needed."
                        .into(),
                );
            }
            if migrated {
                self.persist();
            }
        }
        if self.profiles.is_empty() {
            self.profiles.push(ProfileDraft::default());
        }
        self.selected = self.selected.min(self.profiles.len() - 1);
    }

    /// Saves profiles into the offline project folder (no-op without a
    /// project: there is nowhere they are allowed to live).
    fn persist(&self) {
        let Some(root) = &self.profiles_project else {
            return;
        };
        // Never write a protection opt-out back to disk, even if an
        // in-memory draft somehow carries one.
        let mut profiles = self.profiles.clone();
        for p in &mut profiles {
            p.enforce_mandatory_protection();
        }
        let p = Persisted {
            profiles,
            selected: self.selected,
        };
        if let Ok(text) = serde_json::to_string_pretty(&p) {
            let _ = std::fs::write(project_profiles_file(root), text);
        }
    }

    fn persist_disclaimer(&self) {
        let p = DisclaimerPersisted {
            disclaimer_acknowledged: self.disclaimer_acknowledged,
        };
        let f = config_file();
        if let Some(d) = f.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        if let Ok(text) = serde_json::to_string_pretty(&p) {
            let _ = std::fs::write(f, text);
        }
    }

    pub fn team_active(&self) -> bool {
        self.team.is_some()
    }

    /// Adopts the current on-disk stamp of the open place file into the
    /// refocus fingerprint. Called on focused frames (never on the
    /// focus-gain frame itself, which rescans first), so the studio's
    /// own save of the open place is not later misreported as an
    /// external change. One stat per frame.
    fn adopt_current_place_stamp(&mut self, doc_path: Option<&Path>) {
        let (Some(path), Some(snapshot)) = (doc_path, &mut self.project_snapshot) else {
            return;
        };
        if path.parent() != Some(snapshot.root.as_path()) {
            return;
        }
        let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            return;
        };
        if let Some(entry) = snapshot.places.iter_mut().find(|(_, n, ..)| *n == name) {
            let (len, mtime) = file_stamp(path);
            entry.2 = len;
            entry.3 = mtime;
        }
    }

    /// Adopts the current `assets/` + `export-profiles.json` fingerprint
    /// after the studio's own crawl/export wrote into the project, so
    /// the next refocus does not report the studio's own caching as an
    /// external change. Place stamps are deliberately not adopted here:
    /// a place changed externally during the crawl must still be
    /// reported on refocus.
    fn adopt_assets_and_profiles_fingerprint(&mut self) {
        let (Some(proj), Some(snapshot)) = (&self.offline, &mut self.project_snapshot) else {
            return;
        };
        if proj.root != snapshot.root {
            return;
        }
        let fresh = snapshot_project(proj);
        snapshot.assets = fresh.assets;
        snapshot.profiles_hash = fresh.profiles_hash;
    }
}

fn hash_bytes(bytes: &[u8]) -> u64 {
    let mut h = DefaultHasher::new();
    bytes.hash(&mut h);
    h.finish()
}

/// Wire format: `HELLO <name>\n` once, then frames
/// `PLACE <byte_len> <place_name>\n<bytes>`.
fn write_place(stream: &mut TcpStream, name: &str, bytes: &[u8]) -> std::io::Result<()> {
    let clean: String = name.chars().filter(|c| *c != '\n' && *c != '\r').collect();
    stream.write_all(format!("PLACE {} {}\n", bytes.len(), clean).as_bytes())?;
    stream.write_all(bytes)?;
    stream.flush()
}

fn read_frames(
    stream: TcpStream,
    from: String,
    tx: Sender<TeamMsg>,
    relay: Option<Arc<Mutex<Vec<TcpStream>>>>,
) {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => {
                let _ = tx.send(TeamMsg::Status(format!("{from} disconnected")));
                return;
            }
            Ok(_) => {}
        }
        let line = line.trim_end();
        if let Some(rest) = line.strip_prefix("PLACE ") {
            let mut parts = rest.splitn(2, ' ');
            let Some(len) = parts.next().and_then(|s| s.parse::<usize>().ok()) else {
                continue;
            };
            let name = parts.next().unwrap_or("place.rbxl").to_string();
            // Sanity cap so a bad peer cannot make us allocate unboundedly.
            if len > 512 * 1024 * 1024 {
                let _ = tx.send(TeamMsg::Error(format!("{from} sent an oversized place")));
                return;
            }
            let mut bytes = vec![0u8; len];
            if reader.read_exact(&mut bytes).is_err() {
                let _ = tx.send(TeamMsg::Status(format!("{from} disconnected")));
                return;
            }
            if let Some(writers) = &relay {
                // Host: relay a joiner's place to the other joiners.
                if let Ok(mut ws) = writers.lock() {
                    ws.retain_mut(|w| write_place(w, &name, &bytes).is_ok());
                }
            }
            let _ = tx.send(TeamMsg::Place { from: from.clone(), name, bytes });
        }
        // HELLO and anything else: informational only.
    }
}

// POPUP-RENDER-HARNESS:BEGIN
// Everything between these markers is extracted verbatim by
// tools/popup-render-harness/build.rs and drawn headlessly at
// several screen sizes, so the screenshots exercise this exact
// code. Keep it dependent only on egui, ProfileDraft,
// TargetPlatform, unique_duplicate_profile_name and
// crate::file_dialog::Purpose.
/// Export Profiles window size for a screen of `screen_w`x`screen_h`
/// (egui points, so already DPI/zoom scaled). The window is a fixed
/// size, never resizable: egui sizes a resizable window to
/// `max(desired, content_min)` without clamping that result to
/// `max_size`, so any content whose minimum height grows with the
/// window (the old vertical `ui.separator()` between the columns
/// took the full available height) makes the window grow past its
/// max, past the screen, with a blank sea under Options and the
/// footer offscreen. A fixed size plus a height budget computed
/// from that size (never from `available_size`) cannot feed back.
fn export_profiles_size(screen_w: f32, screen_h: f32) -> [f32; 2] {
    [
        840.0_f32.min((screen_w - 40.0).max(320.0)),
        646.0_f32.min((screen_h - 40.0).max(320.0)),
    ]
}

/// Height reserved inside the window for everything except the
/// scrolling fields: title bar + frame margins, the pinned Options
/// block (more when its note wraps), and the footer (separator +
/// offline-project label + Export row, plus any extra wrapped
/// lines and the notice area). Measured against the headless
/// renders in tools/popup-render-harness; keep the reserve a few
/// points over the measured pinned height so the content minimum
/// never exceeds the fixed window size.
fn export_profiles_fields_height(window_h: f32, footer_extra_h: f32, notice_h: f32) -> f32 {
    // The 16 field rows are ~385px; never reserve more than that,
    // and keep at least a few rows visible on short screens (the
    // rest scrolls, scrollbar always visible). The reserve covers
    // the pinned Options block with its six checkboxes and the
    // fixed-height scrolling preservation note below them.
    (window_h - 386.0 - footer_extra_h - notice_h).clamp(40.0, 385.0)
}

/// Height of the scrolling preservation note pinned under Options.
/// Fixed (never derived from the text length or the window), so the
/// long note wraps and scrolls inside it instead of growing the
/// window; Options and the footer stay visible at every size.
const EXPORT_PROFILES_NOTE_H: f32 = 60.0;

/// The preservation note under Options, in three parts so the middle
/// part can be bold. Concatenated they are the exact note text;
/// spelling is intentional, do not "fix" it.
const EXPORT_NOTE_BEFORE: &str = "Places are always embedded, scripts always \
    bytecode-compiled, and the payload always encrypted / obfuscated. The idea \
    is that you preserve your games privately and share it with close friends \
    or burn it in physical media without the use of the roblox cloud service ";
const EXPORT_NOTE_BOLD: &str =
    "while keeping your code safe and sound as the rbxl file is obfuscated as stated";
const EXPORT_NOTE_AFTER: &str = ", but UNDER NO CIRCUMTANCES put it in public \
    places to download, or attempt to monetize from it. Exports are meant for \
    game preservation and will copy the contents folder for 100% offline \
    fuctionality, the contents folder by default is the one studio downloaded \
    on first boot from Roblox CDN, due to this you cannot share your game \
    publicly as this is roblox material. (And if you think you can just fork \
    this and make a version where content always get downloaded on standalone \
    startup, please dont. Its still a Roblox place under the hood, you can only \
    publicly distribute or monetize your game in the official platform, please \
    discontinue the use of this software if this are your intentions, THE \
    CREATOR OF RUSTUDIO AND THE OWNER OF THE STANDALONIZATION FORK ARE NOT \
    RESPONSIBLE FOR MISUSE OF THE SOFTWARE. YOU HAVE BEEN WARNED.)";

/// Unique name for a duplicated export profile: `"<name> copy"`, then
/// `"<name> copy 2"`, `"<name> copy 3"`, … — the first candidate not
/// already taken by an existing profile.
fn unique_duplicate_profile_name(name: &str, existing: &[&str]) -> String {
    let base = if name.trim().is_empty() {
        "Profile"
    } else {
        name
    };
    let first = format!("{base} copy");
    if !existing.contains(&first.as_str()) {
        return first;
    }
    (2..)
        .map(|n| format!("{base} copy {n}"))
        .find(|candidate| !existing.contains(&candidate.as_str()))
        .expect("an unused duplicate name always exists")
}

/// What one frame of the Export Profiles window asks the caller to do.
/// The window itself performs no I/O: the caller persists profiles
/// when `changed`, starts the export when `export`, opens the file
/// picker for `pick`, and closes the window when `closed`.
#[derive(Default)]
pub struct ExportProfilesOutcome {
    pub closed: bool,
    pub changed: bool,
    pub export: bool,
    pub pick: Option<crate::file_dialog::Purpose>,
}

/// The offline-project facts the Export Profiles window displays.
pub struct ExportProfilesOffline {
    /// Project root path, as displayed.
    pub root: String,
    /// Number of places in the project (all packed).
    pub places: usize,
}

/// Draw the Export Profiles window for one frame. Kept free of
/// editor state (and of I/O) so the headless render harness in
/// `tools/popup-render-harness` can draw this exact code at several
/// screen sizes and screenshot it; keep its dependencies limited to
/// egui, `ProfileDraft`, `TargetPlatform` and
/// `crate::file_dialog::Purpose`.
pub fn show_export_profiles_window(
    ctx: &egui::Context,
    profiles: &mut Vec<ProfileDraft>,
    selected: &mut usize,
    offline: Option<&ExportProfilesOffline>,
    notice: Option<&str>,
    busy: bool,
    crawling: bool,
) -> ExportProfilesOutcome {
    let mut open = true;
    let mut do_export = false;
    let mut pick: Option<crate::file_dialog::Purpose> = None;
    let mut changed_any = false;
    // Fixed size, centered, clamped inside the screen with a
    // margin. See `export_profiles_size` for why resizable +
    // max_size cannot be trusted to keep this window on screen:
    // a persisted oversized rect, a large UI zoom, or content
    // whose minimum grows with the window all pushed it offscreen
    // with the footer unreachable. Fixed size ignores any
    // persisted rect size, and the layout budget below is derived
    // from this size alone, so the content minimum always fits.
    let screen = ctx.content_rect().size();
    let window_size = export_profiles_size(screen.x, screen.y);
    egui::Window::new("Export Profiles")
        .collapsible(false)
        .resizable(false)
        .open(&mut open)
        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
        .fixed_size(window_size)
        .show(ctx, |ui| {
            ui.spacing_mut().item_spacing = egui::vec2(8.0, 4.0);
            // Deterministic budget from the fixed window size. The
            // fields scroll; Options and the footer are pinned
            // below them and always visible. Nothing here reads
            // `available_size`: sizing content from the space the
            // window happens to offer is what let the window grow
            // frame by frame past the screen.
            let content_w = window_size[0] - 16.0;
            let notice_h = notice
                .map(|notice| {
                    let chars_per_line = (content_w / 7.5).max(40.0);
                    let lines = (notice.chars().count() as f32 / chars_per_line)
                        .ceil()
                        .max(1.0);
                    (lines * 15.0 + 8.0).min(52.0)
                })
                .unwrap_or(0.0);
            let offline_chars = offline.map(|proj| 40 + proj.root.len()).unwrap_or(110);
            let offline_lines =
                (offline_chars as f32 / (content_w / 7.5).max(40.0)).ceil().max(1.0);
            // Footer reserve covers one offline-label line; extra
            // wrapped lines shrink the fields instead of the footer.
            let footer_extra_h = ((offline_lines - 1.0) * 15.0).min(30.0);
            let right_w = ((window_size[0] - 16.0) - 188.0).max(300.0);
            // The Options note is a fixed-height scrolling area, so
            // its height does not depend on the window width.
            let fields_h = export_profiles_fields_height(
                window_size[1],
                footer_extra_h,
                notice_h,
            );
            // Right column: fields + Options block (five checkboxes
            // + the scrolling note). The divider and the profile
            // list are budgeted against this height so neither
            // column can stretch the window.
            let body_h = fields_h + 212.0;
            // Narrower label column on small screens so the fields
            // keep a usable width instead of overflowing sideways.
            let label_w = if right_w < 460.0 { 112.0 } else { 155.0 };
            ui.horizontal_top(|ui| {
                // Profile list
                ui.vertical(|ui| {
                    ui.set_width(150.0);
                    ui.strong("Profiles");
                    let names: Vec<String> =
                        profiles.iter().map(|p| p.name.clone()).collect();
                    egui::ScrollArea::vertical()
                        .id_salt("export_profile_list")
                        .max_height((body_h - 150.0).clamp(60.0, 420.0))
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            for (i, name) in names.iter().enumerate() {
                                if ui
                                    .selectable_label((*selected) == i, name)
                                    .clicked()
                                {
                                    (*selected) = i;
                                    changed_any = true;
                                }
                            }
                        });
                    // Wrapped: Add + Remove + Duplicate do not fit
                    // the 150px profile column on one row.
                    ui.horizontal_wrapped(|ui| {
                        if ui.button("Add").clicked() {
                            let mut p = ProfileDraft::default();
                            p.name = format!("Profile {}", profiles.len() + 1);
                            profiles.push(p);
                            (*selected) = profiles.len() - 1;
                            changed_any = true;
                        }
                        if ui
                            .add_enabled(
                                profiles.len() > 1,
                                egui::Button::new("Remove"),
                            )
                            .clicked()
                        {
                            profiles.remove(*selected);
                            (*selected) = (*selected).min(profiles.len() - 1);
                            changed_any = true;
                        }
                        if ui.button("Duplicate").clicked() {
                            if let Some(mut copy) = profiles.get(*selected)
                                .cloned()
                            {
                                let existing: Vec<&str> = profiles
                                    .iter()
                                    .map(|p| p.name.as_str())
                                    .collect();
                                copy.name =
                                    unique_duplicate_profile_name(&copy.name, &existing);
                                drop(existing);
                                let insert_at = ((*selected) + 1)
                                    .min(profiles.len());
                                profiles.insert(insert_at, copy);
                                (*selected) = insert_at;
                                changed_any = true;
                            }
                        }
                    });
                    ui.add_space(8.0);
                    ui.label("Profiles are saved in the offline project (export-profiles.json).");
                });
                // Divider with an exact budgeted height. A plain
                // vertical `ui.separator()` here takes the full
                // available height, which made the content minimum
                // taller than the window and grew it offscreen.
                let (divider, _) = ui.allocate_exact_size(
                    egui::vec2(9.0, body_h),
                    egui::Sense::hover(),
                );
                ui.painter().vline(
                    divider.center().x,
                    divider.y_range(),
                    ui.visuals().widgets.noninteractive.bg_stroke,
                );
                // Selected profile fields. Explicit vertical layout:
                // inheriting horizontal_top here is what stretched the
                // checkbox row off the right edge of the window.
                ui.vertical(|ui| {
                    ui.set_width(right_w);
                    let sel = *selected;
                    let p = &mut profiles[sel];
                    let mut changed = false;
                    egui::ScrollArea::vertical()
                        .id_salt("export_profile_fields_scroll")
                        .max_height(fields_h)
                        .auto_shrink([false, true])
                        .scroll_bar_visibility(
                            egui::scroll_area::ScrollBarVisibility::AlwaysVisible,
                        )
                        .show(ui, |ui| {
                            ui.vertical(|ui| {
                                // Label column + spacing + scrollbar.
                                let field_w =
                                    (right_w - label_w - 30.0).clamp(130.0, 560.0);
                                egui::Grid::new("export_profile_fields")
                                    .num_columns(2)
                                    .spacing([10.0, 3.0])
                                    .show(ui, |ui| {
                                        fn row(
                                            ui: &mut egui::Ui,
                                            label: &str,
                                            hint: Option<&str>,
                                            v: &mut String,
                                            w: f32,
                                            label_w: f32,
                                            changed: &mut bool,
                                        ) {
                                            let label_resp = ui.add_sized(
                                                [label_w, 20.0],
                                                egui::Label::new(label).wrap(),
                                            );
                                            if let Some(hint) = hint {
                                                let _ = label_resp.on_hover_text(hint);
                                            }
                                            let edit = ui.add(
                                                egui::TextEdit::singleline(v).desired_width(w),
                                            );
                                            *changed |= edit.changed();
                                            if let Some(hint) = hint {
                                                let _ = edit.on_hover_text(hint);
                                            }
                                            ui.end_row();
                                        }
                                        row(ui, "Profile name", None, &mut p.name, field_w, label_w, &mut changed);
                                        row(ui, "Game name", None, &mut p.game_name, field_w, label_w, &mut changed);
                                        // Bundle/package id only applies to
                                        // Mac/Android; grey it out elsewhere
                                        // (value preserved across switches).
                                        {
                                            let bundle_enabled = matches!(
                                                p.platform.as_str(),
                                                "Mac" | "Android"
                                            );
                                            let label = if bundle_enabled {
                                                egui::Label::new("Bundle / package id")
                                            } else {
                                                egui::Label::new(
                                                    egui::RichText::new("Bundle / package id")
                                                        .color(ui.visuals().weak_text_color()),
                                                )
                                            }
                                            .wrap();
                                            let label_resp =
                                                ui.add_sized([label_w, 20.0], label);
                                            let _ = label_resp.on_hover_text(
                                                "Mac/Android; blank = auto",
                                            );
                                            let edit = ui.add_enabled(
                                                bundle_enabled,
                                                egui::TextEdit::singleline(
                                                    &mut p.bundle_id,
                                                )
                                                .desired_width(field_w),
                                            );
                                            changed |= edit.changed();
                                            let _ = edit.on_hover_text(
                                                "Mac/Android; blank = auto",
                                            );
                                            ui.end_row();
                                        }
                                        row(ui, "Creator", None, &mut p.creator, field_w, label_w, &mut changed);
                                        row(ui, "GameId", None, &mut p.game_id, field_w, label_w, &mut changed);
                                        row(ui, "Default UserId", None, &mut p.default_user_id, field_w, label_w, &mut changed);
                                        row(ui, "Default username", None, &mut p.default_username, field_w, label_w, &mut changed);
                                        row(ui, "Default display name", None, &mut p.default_display_name, field_w, label_w, &mut changed);
                                        for (label, value, purpose) in [
                                            ("Icon", &mut p.icon_path, crate::file_dialog::Purpose::ExportIcon),
                                            ("Template path", &mut p.template_path, crate::file_dialog::Purpose::ExportTemplate),
                                            ("Output folder", &mut p.output_dir, crate::file_dialog::Purpose::ExportOutputDir),
                                            ("Contents folder", &mut p.contents_dir, crate::file_dialog::Purpose::ExportContentsDir),
                                        ] {
                                            ui.add_sized(
                                                [label_w, 20.0],
                                                egui::Label::new(label).wrap(),
                                            );
                                            ui.horizontal(|ui| {
                                                changed |= ui
                                                    .add(
                                                        egui::TextEdit::singleline(value)
                                                            .desired_width((field_w - 76.0).max(120.0)),
                                                    )
                                                    .changed();
                                                if ui.button("Browse…").clicked() {
                                                    pick = Some(purpose);
                                                }
                                            });
                                            ui.end_row();
                                        }
                                        ui.add_sized([label_w, 20.0], egui::Label::new("Platform").wrap());
                                        egui::ComboBox::from_id_salt("export_platform").width(field_w)
                                            .selected_text(p.platform.clone())
                                            .show_ui(ui, |ui| {
                                                for platform in TargetPlatform::ALL {
                                                    let v = platform.label();
                                                    changed |= ui
                                                        .selectable_value(&mut p.platform, v.into(), v)
                                                        .changed();
                                                }
                                            });
                                        ui.end_row();
                                        // Mac/Android are Client-only:
                                        // no Server choice is offered.
                                        let platform = p.platform();
                                        if !platform.allows_server() && p.template == "Server" {
                                            p.template = "Client".into();
                                            changed = true;
                                        }
                                        if platform.forces_single_file() && !p.single_file {
                                            p.single_file = true;
                                            changed = true;
                                        }
                                        ui.add_sized([label_w, 20.0], egui::Label::new("Template").wrap());
                                        if platform.allows_server() {
                                            egui::ComboBox::from_id_salt("export_template").width(field_w)
                                                .selected_text(p.template.clone())
                                                .show_ui(ui, |ui| {
                                                    for v in ["Client", "Server"] {
                                                        changed |= ui
                                                            .selectable_value(&mut p.template, v.into(), v)
                                                            .changed();
                                                    }
                                                });
                                        } else {
                                            ui.add_sized([field_w, 20.0], egui::Label::new("Client (Server is Windows/Linux only)").wrap());
                                        }
                                        ui.end_row();
                                        ui.add_sized([label_w, 20.0], egui::Label::new("Teleport mode").wrap());
                                        egui::ComboBox::from_id_salt("export_teleport").width(field_w)
                                            .selected_text(match p.teleport_mode.as_str() {
                                                "HostTeleportsAll" => "Host teleports all",
                                                "LocalTeleport" => "Local teleport",
                                                _ => "Multi-instance (default)",
                                            })
                                            .show_ui(ui, |ui| {
                                                for (v, label) in [
                                                    ("MultiInstance", "Multi-instance (default)"),
                                                    ("HostTeleportsAll", "Host teleports all"),
                                                    ("LocalTeleport", "Local teleport"),
                                                ] {
                                                    changed |= ui
                                                        .selectable_value(
                                                            &mut p.teleport_mode,
                                                            v.into(),
                                                            label,
                                                        )
                                                        .changed();
                                                }
                                            });
                                        ui.end_row();
                                    });
                            });
                        });
                    ui.add_space(8.0);
                    ui.separator();
                    ui.strong("Options");
                    changed |= ui
                        .checkbox(&mut p.allow_multiplayer, "Allow multiplayer")
                        .changed();
                    // Mac/Android: single-file toggle forced on and
                    // disabled.
                    match p.platform() {
                        TargetPlatform::Mac => {
                            ui.add_enabled(
                                false,
                                egui::Checkbox::new(&mut true, "Single-file .app bundle"),
                            );
                        }
                        TargetPlatform::Android => {
                            ui.add_enabled(
                                false,
                                egui::Checkbox::new(
                                    &mut true,
                                    "Single signed .apk (all ABIs)",
                                ),
                            );
                        }
                        _ => {
                            changed |= ui
                                .checkbox(&mut p.single_file, "Single-file executable")
                                .changed();
                        }
                    }
                    changed |= ui
                        .checkbox(
                            &mut p.allow_config_identity,
                            "Allow changing identity in Config",
                        )
                        .changed();
                    changed |= ui
                        .checkbox(&mut p.debug_logs, "Debug logs")
                        .on_hover_text(
                            "Off (default): no standalone.log is written. On: logs \
                             are written for testing. On Android, on also makes \
                             the exported APK debuggable, so run-as/adb can read \
                             the app's private data; leave it off for copies \
                             you share.",
                        )
                        .changed();
                    changed |= ui
                        .checkbox(&mut p.block_user_id_1, "Block UserId 1")
                        .on_hover_text(
                            "On (default): a client joining with UserId 1 is \
                             disconnected immediately, so nobody can claim \
                             creator/admin power. The host is unaffected.",
                        )
                        .changed();
                    // Server only: a Client profile shows it greyed out
                    // and ignores it.
                    let is_server = p.template == "Server" && p.platform().allows_server();
                    changed |= ui
                        .add_enabled(
                            is_server,
                            egui::Checkbox::new(&mut p.sleep_places, "Sleep Places"),
                        )
                        .on_hover_text(
                            "Server only. On (default): a place instance starts \
                             when the first player joins it and shuts off when \
                             empty. Off: every place instance starts at server \
                             startup and never sleeps, even with nobody in it.",
                        )
                        .changed();
                    changed |= ui
                        .checkbox(&mut p.recrawl_on_export, "Re-crawl on export")
                        .on_hover_text(
                            "Off: export packs the assets already crawled into the \
                             project. On: re-crawl referenced assets first.",
                        )
                        .changed();
                    // Long preservation note: wraps inside a
                    // fixed-height scrolling area so it can never
                    // grow the window or push Options/footer out.
                    egui::ScrollArea::vertical()
                        .id_salt("export_profile_preservation_note")
                        .max_height(EXPORT_PROFILES_NOTE_H)
                        .auto_shrink([false, false])
                        .scroll_bar_visibility(
                            egui::scroll_area::ScrollBarVisibility::AlwaysVisible,
                        )
                        .show(ui, |ui| {
                            let size = ui
                                .style()
                                .text_styles
                                .get(&egui::TextStyle::Body)
                                .map(|font| font.size)
                                .unwrap_or(14.0);
                            let color = ui.visuals().text_color();
                            // The studio registers a real bold face;
                            // where it is absent (headless harness)
                            // fall back to egui's strong color
                            // instead of naming an unbound family,
                            // which epaint panics on.
                            let has_bold = ui.ctx().fonts(|f| {
                                f.definitions().families.contains_key(
                                    &egui::FontFamily::Name("bold".into()),
                                )
                            });
                            let bold_font = if has_bold {
                                egui::FontId::new(
                                    size,
                                    egui::FontFamily::Name("bold".into()),
                                )
                            } else {
                                egui::FontId::proportional(size)
                            };
                            let mut job = egui::text::LayoutJob::default();
                            job.wrap.max_width = (right_w - 18.0).max(120.0);
                            for (text, font, color) in [
                                (EXPORT_NOTE_BEFORE, egui::FontId::proportional(size), color),
                                (EXPORT_NOTE_BOLD, bold_font, ui.visuals().strong_text_color()),
                                (EXPORT_NOTE_AFTER, egui::FontId::proportional(size), color),
                            ] {
                                job.append(
                                    text,
                                    0.0,
                                    egui::TextFormat {
                                        font_id: font,
                                        color,
                                        ..Default::default()
                                    },
                                );
                            }
                            ui.add(egui::Label::new(job).wrap());
                        });
                    if changed {
                        changed_any = true;
                    }
                });
            });
            ui.separator();
            if let Some(proj) = offline {
                ui.add(
                    egui::Label::new(format!(
                        "Offline project: {} ({} place(s), all packed)",
                        proj.root,
                        proj.places
                    ))
                    .wrap(),
                );
            } else {
                ui.add(
                    egui::Label::new(
                        "No offline project open. Save as Offline Project first; standalones only export from an offline project.",
                    )
                    .wrap(),
                );
            }
            if let Some(notice) = notice {
                egui::ScrollArea::vertical()
                    .id_salt("export_profile_notice")
                    .max_height(52.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.add(egui::Label::new(notice.to_owned()).wrap());
                    });
            }
            ui.horizontal(|ui| {
                let can_export = !busy && offline.is_some();
                if ui
                    .add_enabled(can_export, egui::Button::new("Export"))
                    .clicked()
                {
                    do_export = true;
                }
                if busy {
                    ui.spinner();
                    // Crawling text only while a re-crawl is
                    // actually running; otherwise it is just the
                    // export itself.
                    if crawling {
                        ui.label("Crawling assets, then exporting…");
                    } else {
                        ui.label("Exporting your game!");
                    }
                }
            });
        });
    ExportProfilesOutcome {
        closed: !open,
        changed: changed_any,
        export: do_export,
        pick,
    }
}
// POPUP-RENDER-HARNESS:END

impl Editor {
    // ------------------------------------------------------------ actions

    pub fn standalone_open_asset_server(&mut self) {
        self.standalone.asset_text = load_asset_server_config()
            .prefix
            .unwrap_or_else(|| DEFAULT_ASSET_SERVER_PREFIX.into());
        self.standalone.asset_open = true;
    }

    fn standalone_ensure_profiles(&mut self) {
        self.standalone_refresh_offline(false);
        let root = self.standalone.offline.as_ref().map(|p| p.root.clone());
        self.standalone.ensure_loaded(root.as_deref());
    }

    /// Every asset id referenced by the open place and every other place
    /// in the offline project (StarterCharacter pass included, via
    /// `collect_document_asset_refs`).
    fn standalone_project_asset_ids(&self) -> Vec<u64> {
        let mut ids: Vec<u64> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut push = |id: u64, ids: &mut Vec<u64>| {
            if id != 0 && seen.insert(id) {
                ids.push(id);
            }
        };
        for a in rustudio_core::assets::collect_document_asset_refs(&self.game.doc) {
            push(a.id, &mut ids);
        }
        if let Some(proj) = &self.standalone.offline {
            for entry in &proj.places {
                let path = proj.root.join(&entry.file_name);
                if self.game.doc.path.as_deref() == Some(path.as_path()) {
                    continue;
                }
                if let Ok(bytes) = std::fs::read(&path) {
                    if let Ok(doc) = rustudio_core::doc::Document::from_place_bytes(
                        &bytes,
                        entry.file_name.clone(),
                    ) {
                        for a in rustudio_core::assets::collect_document_asset_refs(&doc) {
                            push(a.id, &mut ids);
                        }
                    }
                }
            }
        }
        ids
    }

    /// Implicit terrain material packs across the project's places
    /// (see `implicit_terrain_pack_ids`): engine assets no instance
    /// names, without which an offline standalone draws terrain white.
    fn standalone_terrain_asset_ids(&self) -> Vec<u64> {
        let mut ids: Vec<u64> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut push_all = |found: Vec<u64>, ids: &mut Vec<u64>| {
            for id in found {
                if id != 0 && seen.insert(id) {
                    ids.push(id);
                }
            }
        };
        push_all(
            rustudio_core::assets::implicit_terrain_pack_ids(&self.game.doc),
            &mut ids,
        );
        if let Some(proj) = &self.standalone.offline {
            for entry in &proj.places {
                let path = proj.root.join(&entry.file_name);
                if self.game.doc.path.as_deref() == Some(path.as_path()) {
                    continue;
                }
                if let Ok(bytes) = std::fs::read(&path) {
                    if let Ok(doc) = rustudio_core::doc::Document::from_place_bytes(
                        &bytes,
                        entry.file_name.clone(),
                    ) {
                        push_all(
                            rustudio_core::assets::implicit_terrain_pack_ids(&doc),
                            &mut ids,
                        );
                    }
                }
            }
        }
        ids
    }

    /// Force-unload + re-request assets in the background: every id is
    /// fetched from the network again (bypassing memory/disk/project
    /// caches), and only successful responses land in the project's
    /// `assets/` folder. `only_missing` limits it to ids the project
    /// does not already hold.
    fn standalone_start_crawl(&mut self, only_missing: bool, why: &str) {
        if self.standalone.crawl_rx.is_some() {
            return;
        }
        let Some(proj) = self.standalone.offline.clone() else {
            return;
        };
        let mut ids = self.standalone_project_asset_ids();
        if only_missing {
            let assets_dir = proj.root.join("assets");
            ids.retain(|id| {
                !std::fs::read_dir(&assets_dir).is_ok_and(|entries| {
                    entries.flatten().any(|e| {
                        let name = e.file_name().to_string_lossy().into_owned();
                        name == id.to_string()
                            || name
                                .strip_prefix(&id.to_string())
                                .is_some_and(|rest| rest.starts_with('.'))
                    })
                })
            });
        }
        if ids.is_empty() {
            return;
        }
        // Unload in-memory copies so the reload really re-requests.
        self.game.assets.trim_memory();
        self.game.textures.evict_all_loose();
        let (tx, rx) = channel();
        self.standalone.crawl_rx = Some(rx);
        let why = why.to_string();
        self.system(format!(
            "Crawling {} asset(s) into {} ({why}); re-requesting every one",
            ids.len(),
            proj.root.join("assets").display()
        ));
        let _ = std::thread::Builder::new()
            .name("standalone-crawl".into())
            .spawn(move || {
                let report = rustudio_core::assets::force_recrawl_assets(&ids);
                let mut msg = format!(
                    "Asset crawl ({why}): {} requested, {} cached into the project, {} failed",
                    report.requested,
                    report.cached,
                    report.failed.len()
                );
                for (id, e) in report.failed.iter().take(5) {
                    msg.push_str(&format!("\n  asset {id}: {e}"));
                }
                if report.failed.len() > 5 {
                    msg.push_str(&format!("\n  … and {} more", report.failed.len() - 5));
                }
                let _ = tx.send(msg);
            });
    }

    pub fn standalone_open_export(&mut self) {
        self.standalone_ensure_profiles();
        if self.standalone.offline.is_none() {
            // Standalones export from an offline project only: profiles,
            // places and crawled assets all live there.
            let msg = "Export to Standalone needs an offline project:                        use File > Save as Offline Project first, then export from it.";
            self.standalone.notice = Some(msg.into());
            self.warn(msg);
            return;
        }
        // Prefill a fresh profile from the open place.
        let sel = self.standalone.selected;
        let p = &mut self.standalone.profiles[sel];
        if p.game_name.is_empty() {
            p.game_name = self.game.doc.title.clone();
        }
        if let Some(o) = &self.game.doc.cloud {
            if p.creator.is_empty() {
                p.creator = o.creator_name.clone();
            }
            if p.game_id.is_empty() && o.universe_id != 0 {
                p.game_id = o.universe_id.to_string();
            }
        }
        self.standalone.persist();
        if !self.standalone.disclaimer_acknowledged {
            self.standalone.disclaimer_open = true;
            self.standalone.disclaimer_started = Some(Instant::now());
        } else {
            self.standalone.export_open = true;
        }
    }

    /// File > Save as Offline Project: pick a folder, write the current
    /// place as `<PlaceId>.rbxl` plus `assets/` + `offline-project.json`
    /// (via the core API), then reopen it as an offline project.
    pub fn standalone_save_as_offline_project(&mut self) {
        if self.refuse_during_play("save as an offline project") {
            return;
        }
        use crate::file_dialog::{Kind, Purpose};
        let d = rfd::AsyncFileDialog::new().set_title("Save as Offline Project");
        self.dialogs.start(Purpose::OfflineProjectFolder, d, Kind::PickFolder);
    }

    pub fn standalone_offline_folder_picked(&mut self, root: PathBuf) {
        let place_id = self
            .game
            .doc
            .cloud
            .as_ref()
            .map(|o| o.place_id)
            .filter(|&id| id != 0)
            .or_else(|| {
                self.game
                    .doc
                    .path
                    .as_deref()
                    .and_then(|p| p.file_stem())
                    .and_then(|s| s.to_str())
                    .and_then(|s| s.parse::<u64>().ok())
            })
            .unwrap_or(1);
        let bytes = match self.with_restored_anim_pose(|ed| ed.game.doc.encode_all(false)) {
            Ok(b) => b,
            Err(e) => return self.error(format!("Save as Offline Project: {e}")),
        };
        if let Err(e) = std::fs::create_dir_all(root.join("assets")) {
            return self.error(format!("Save as Offline Project: {e}"));
        }
        let place_path = root.join(format!("{place_id}.rbxl"));
        if let Err(e) = std::fs::write(&place_path, &bytes) {
            return self.error(format!("Save as Offline Project: {e}"));
        }
        if let Err(e) = save_offline_project(&root, place_id) {
            return self.error(format!("Save as Offline Project: {e}"));
        }
        self.system(format!(
            "Saved offline project to {} (main scene {place_id}.rbxl); reopening it",
            root.display()
        ));
        // Reload automatically as an offline project.
        self.standalone.offline_checked_path = None;
        self.open_path(place_path);
        self.standalone_refresh_offline(true);
        self.ui.panel_requests.push((crate::app::Tab::FileSync, Some(true)));
        // Force-unload + re-request every asset so the new project
        // actually crawls them (they may only exist in memory/cache).
        self.standalone_start_crawl(false, "offline project created");
    }

    /// Detect whether the open place sits inside an offline project and, if
    /// so, point the asset cache + DataStore savefile at the project folder.
    /// Called after opens and once a frame (cheap path check).
    pub fn standalone_refresh_offline(&mut self, force: bool) {
        let path = self.game.doc.path.clone();
        if !force && path == self.standalone.offline_checked_path {
            return;
        }
        self.standalone.offline_checked_path = path.clone();
        let found = path.as_deref().and_then(|p| {
            let mut dir = p.parent();
            // The place file normally sits in the project root; allow a
            // couple of levels of nesting.
            for _ in 0..4 {
                let d = dir?;
                if is_offline_project(d) {
                    if let Ok(proj) = scan_offline_project(d) {
                        return Some(proj);
                    }
                }
                dir = d.parent();
            }
            None
        });
        let changed = found.as_ref().map(|p| &p.root) != self.standalone.offline.as_ref().map(|p| &p.root);
        self.standalone.offline = found;
        // A scan just happened (open/switch/force): reset the refocus
        // fingerprint to what is on disk now, so the next focus gain
        // only reports changes made after this point.
        self.standalone.project_snapshot =
            self.standalone.offline.as_ref().map(snapshot_project);
        if changed {
            let root = self.standalone.offline.as_ref().map(|p| p.root.clone());
            self.standalone.ensure_loaded(root.as_deref());
            if !force && root.is_some() {
                // Project load: force-request anything the project does
                // not already hold (bypassing memory/disk caches).
                self.standalone_start_crawl(true, "offline project loaded");
            }
        }
        if changed || force {
            match &self.standalone.offline {
                Some(proj) => {
                    rustudio_core::assets::set_offline_project_assets_dir(Some(
                        proj.root.join("assets"),
                    ));
                    rustudio_engine::standalone::set_datastore_savefile_dir(Some(
                        proj.root.clone(),
                    ));
                }
                None => {
                    rustudio_core::assets::set_offline_project_assets_dir(None);
                    rustudio_engine::standalone::set_datastore_savefile_dir(None);
                }
            }
        }
    }

    /// Window-refocus recheck: the studio window just regained OS focus,
    /// so rescan the offline project folder for places/assets/export
    /// profiles added, removed or changed externally (e.g. an `.rbxl`
    /// copied in from Explorer/Finder) and refresh the Project Tree /
    /// main-scene list / export profiles without a restart.
    ///
    /// Only called on a focus-gain transition and debounced to at most
    /// once per 750 ms. It never reloads or saves the open place, so
    /// unsaved edits are untouched even when the open place's own file
    /// changed or vanished on disk (that is reported, not acted on);
    /// other places are read from disk when switched to or exported, so
    /// a changed sibling needs no reload here either. Returns whether
    /// anything changed (caller requests a repaint).
    fn standalone_focus_rescan(&mut self) -> bool {
        if self
            .standalone
            .last_focus_rescan
            .is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(750))
        {
            return false;
        }
        self.standalone.last_focus_rescan = Some(Instant::now());

        let Some(old) = self.standalone.offline.clone() else {
            // No project was open: one may have appeared around the open
            // place while we were unfocused (offline-project.json +
            // places dropped in). Rediscover it; refresh_offline resets
            // the fingerprint, loads profiles and points the asset /
            // DataStore dirs at the folder. No asset crawl on refocus:
            // opening/exporting still crawls as before.
            self.standalone_refresh_offline(true);
            if let Some(proj) = &self.standalone.offline {
                let msg = format!(
                    "Offline project detected in {} ({} place(s))",
                    proj.root.display(),
                    proj.places.len()
                );
                self.system(msg);
                return true;
            }
            return false;
        };

        let root = old.root.clone();
        if !is_offline_project(&root) {
            // Folder renamed/deleted or marker removed externally. Keep
            // the open document exactly as-is (unsaved edits included);
            // the project is simply no longer there to export from.
            self.standalone.offline = None;
            self.standalone.project_snapshot = None;
            rustudio_core::assets::set_offline_project_assets_dir(None);
            rustudio_engine::standalone::set_datastore_savefile_dir(None);
            self.warn(format!(
                "Offline project folder {} is gone or no longer an offline \
                 project; the open place is kept as-is",
                root.display()
            ));
            return true;
        }
        let scanned = match scan_offline_project(&root) {
            Ok(proj) => proj,
            Err(e) => {
                self.warn(format!("Could not rescan offline project: {e}"));
                return false;
            }
        };
        let new_snapshot = snapshot_project(&scanned);
        let baseline = self
            .standalone
            .project_snapshot
            .clone()
            .filter(|s| s.root == root);

        // Place list diff against what the UI was showing.
        let added: Vec<u64> = scanned
            .places
            .iter()
            .map(|p| p.place_id)
            .filter(|id| !old.places.iter().any(|p| p.place_id == *id))
            .collect();
        let removed: Vec<u64> = old
            .places
            .iter()
            .map(|p| p.place_id)
            .filter(|id| !scanned.places.iter().any(|p| p.place_id == *id))
            .collect();
        // Same id, different size/mtime since the last scan.
        let changed_places: Vec<u64> = match &baseline {
            Some(base) => new_snapshot
                .places
                .iter()
                .filter(|(id, name, len, mtime)| {
                    base.places.iter().any(|(bid, bname, blen, bmtime)| {
                        bid == id && bname == name && (blen != len || bmtime != mtime)
                    })
                })
                .map(|(id, ..)| *id)
                .collect(),
            None => Vec::new(),
        };
        let assets_changed = baseline
            .as_ref()
            .is_some_and(|base| base.assets != new_snapshot.assets);

        let mut notes: Vec<String> = Vec::new();
        if !added.is_empty() {
            notes.push(format!(
                "new place(s) {}",
                added
                    .iter()
                    .map(|id| format!("{id}.rbxl"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if !removed.is_empty() {
            notes.push(format!(
                "removed place(s) {}",
                removed
                    .iter()
                    .map(|id| format!("{id}.rbxl"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if !changed_places.is_empty() {
            notes.push(format!(
                "changed place(s) {}",
                changed_places
                    .iter()
                    .map(|id| format!("{id}.rbxl"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if scanned.main_place_id != old.main_place_id {
            // Includes the removed-main-scene case: scan_offline_project
            // already fell back to the first remaining place (or 0), and
            // offline-project.json is left alone so restoring the file
            // restores the recorded main scene.
            if removed.contains(&old.main_place_id) {
                notes.push(if scanned.main_place_id != 0 {
                    format!(
                        "main scene {}.rbxl was removed; main scene is now {}.rbxl",
                        old.main_place_id, scanned.main_place_id
                    )
                } else {
                    format!(
                        "main scene {}.rbxl was removed; the project has no places left",
                        old.main_place_id
                    )
                });
            } else if scanned.main_place_id != 0 {
                notes.push(format!("main scene is now {}.rbxl", scanned.main_place_id));
            }
        }
        if assets_changed {
            notes.push("assets/ changed".to_string());
            // Drop in-memory copies so changed/new asset files are
            // re-read from the project folder instead of serving stale
            // bytes. Skipped while a crawl/export is in flight (those
            // already trim/re-read, and the fingerprint below adopts
            // the new state either way).
            if self.standalone.crawl_rx.is_none() && self.standalone.export_rx.is_none() {
                self.game.assets.trim_memory();
                self.game.textures.evict_all_loose();
            }
        }

        // Export profiles changed externally? Only reload when the file
        // hash moved since the last scan AND the file is not exactly
        // what our own persist() last wrote (profile edits persist on
        // every change, so an external edit is the only other writer;
        // reloading then cannot clobber unsaved UI edits).
        let mut profiles_reloaded = false;
        let mut profiles_persisted = false;
        if let Some(base) = &baseline {
            if base.profiles_hash != new_snapshot.profiles_hash
                && self.standalone.profiles_project.as_deref() == Some(root.as_path())
            {
                match std::fs::read(project_profiles_file(&root)) {
                    Ok(bytes) => {
                        let mut enforced = self.standalone.profiles.clone();
                        for p in &mut enforced {
                            p.enforce_mandatory_protection();
                        }
                        let own_write = serde_json::to_string_pretty(&Persisted {
                            profiles: enforced,
                            selected: self.standalone.selected,
                        })
                        .is_ok_and(|text| hash_bytes(text.as_bytes()) == hash_bytes(&bytes));
                        if !own_write {
                            match serde_json::from_slice::<Persisted>(&bytes) {
                                Ok(mut p) => {
                                    if p.profiles.is_empty() {
                                        p.profiles.push(ProfileDraft::default());
                                    }
                                    let mut migrated = false;
                                    let mut web_migrated = false;
                                    for draft in &mut p.profiles {
                                        web_migrated |=
                                            is_removed_web_platform(&draft.platform);
                                        migrated |= draft.enforce_mandatory_protection();
                                    }
                                    if web_migrated {
                                        self.standalone.notice = Some(
                                            "The Web export platform was removed; \
                                             profile(s) that used it were migrated \
                                             to Windows."
                                                .into(),
                                        );
                                    }
                                    self.standalone.selected =
                                        p.selected.min(p.profiles.len() - 1);
                                    self.standalone.profiles = p.profiles;
                                    profiles_reloaded = true;
                                    if migrated {
                                        // Rewrite with protections on.
                                        self.standalone.persist();
                                        profiles_persisted = true;
                                    }
                                }
                                Err(e) => {
                                    self.warn(format!(
                                        "export-profiles.json changed on disk but could \
                                         not be parsed ({e}); keeping the profiles in memory"
                                    ));
                                }
                            }
                        }
                    }
                    Err(_) => {
                        // Deleted externally: keep the in-memory profiles
                        // (the next profile edit recreates the file).
                        notes.push(
                            "export-profiles.json was removed; keeping profiles in memory"
                                .to_string(),
                        );
                    }
                }
            }
        }
        if profiles_reloaded {
            notes.push("export profiles reloaded".to_string());
        }

        // The open place's own file: report, never reload/save over it.
        let current = self.game.doc.path.clone();
        let current_in_project = current
            .as_deref()
            .is_some_and(|p| p.parent() == Some(root.as_path()));
        let mut current_warning: Option<String> = None;
        if current_in_project {
            let current_name = current
                .as_deref()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().into_owned());
            let still_listed = current_name.as_ref().is_some_and(|name| {
                scanned.places.iter().any(|p| &p.file_name == name)
            });
            let current_id = current
                .as_deref()
                .and_then(|p| p.file_stem())
                .and_then(|s| s.to_str())
                .and_then(|s| s.parse::<u64>().ok());
            if !still_listed && current.as_deref().is_some_and(|p| !p.is_file()) {
                current_warning = Some(
                    "The open place's file was removed from the project folder; \
                     the open document (and any unsaved edits) is kept as-is"
                        .to_string(),
                );
            } else if current_id.is_some_and(|id| changed_places.contains(&id)) {
                current_warning = Some(
                    "The open place's file changed on disk outside the studio; \
                     it was not reloaded, so unsaved edits are untouched \
                     (saving will overwrite the external change)"
                        .to_string(),
                );
            }
        }

        let any_change = !notes.is_empty() || current_warning.is_some();
        self.standalone.offline = Some(scanned);
        self.standalone.project_snapshot = Some(if profiles_persisted {
            // persist() rewrote export-profiles.json; fingerprint the
            // migrated file, not the pre-migration one.
            snapshot_project(self.standalone.offline.as_ref().unwrap())
        } else {
            new_snapshot
        });
        if !notes.is_empty() {
            self.system(format!(
                "Offline project rescanned on refocus: {}",
                notes.join("; ")
            ));
        }
        if let Some(w) = current_warning {
            self.warn(w);
        }
        any_change
    }

    /// Opening a folder that is an offline project opens its main scene.
    /// Returns true when it handled the folder.
    pub fn standalone_try_open_offline_folder(&mut self, dir: &Path) -> bool {
        let Ok(proj) = scan_offline_project(dir) else {
            return false;
        };
        if !is_offline_project(dir) {
            return false;
        }
        let main = proj
            .places
            .iter()
            .find(|p| p.place_id == proj.main_place_id)
            .or_else(|| proj.places.first())
            .map(|p| proj.root.join(&p.file_name));
        match main {
            Some(place) => {
                self.open_path(place);
                self.standalone_refresh_offline(true);
                self.standalone_start_crawl(true, "offline project loaded");
                true
            }
            None => {
                self.error(format!(
                    "Offline project {} has no .rbxl places yet",
                    dir.display()
                ));
                true
            }
        }
    }

    fn standalone_set_main_scene(&mut self, place_id: u64) {
        let Some(proj) = self.standalone.offline.clone() else {
            return self.warn("Open an offline project first (File > Save as Offline Project)");
        };
        match save_offline_project(&proj.root, place_id) {
            Ok(proj) => {
                self.standalone.project_snapshot = Some(snapshot_project(&proj));
                self.standalone.offline = Some(proj);
                self.system(format!("Main scene is now {place_id}.rbxl"));
            }
            Err(e) => self.error(format!("Could not set main scene: {e}")),
        }
    }

    /// Explorer context action: the open place becomes the main scene.
    pub fn standalone_set_current_as_main_scene(&mut self) {
        let id = self
            .game
            .doc
            .path
            .as_deref()
            .and_then(|p| p.file_stem())
            .and_then(|s| s.to_str())
            .and_then(|s| s.parse::<u64>().ok());
        match id {
            Some(id) => self.standalone_set_main_scene(id),
            None => self.warn(
                "The open place is not a <PlaceId>.rbxl inside an offline project",
            ),
        }
    }

    // ------------------------------------------------------------ windows

    /// All standalone windows; call once a frame (editor + start page).
    pub fn standalone_windows(&mut self, ctx: &egui::Context) {
        if !self.standalone.asset_applied {
            self.standalone.asset_applied = true;
            rustudio_core::assets::set_asset_server_prefix(
                load_asset_server_config().prefix,
            );
        }
        // Window-refocus recheck. This runs once a frame on the main
        // studio window (editor, start page and mobile paths in
        // app.rs), which is where egui reports OS focus: `i.focused`
        // plus `Event::WindowFocused` (the same event app.rs uses for
        // account.window_shown). The event catches a gain whose
        // unfocused frames never ran; the transition catches a gain
        // with no event. Rescan itself is debounced.
        let (focused, focus_gained_event) = ctx.input(|i| {
            (
                i.focused,
                i.events.contains(&egui::Event::WindowFocused(true)),
            )
        });
        let focus_gained =
            focus_gained_event || (focused && !self.standalone.window_focused);
        self.standalone.window_focused = focused;
        if focus_gained && self.standalone_focus_rescan() {
            ctx.request_repaint();
        } else if focused && !focus_gained {
            // While focused, a stamp change on the open place file is
            // our own save; adopt it so refocus doesn't flag it.
            let doc_path = self.game.doc.path.clone();
            self.standalone.adopt_current_place_stamp(doc_path.as_deref());
        }
        self.standalone_refresh_offline(false);
        self.standalone_team_tick(ctx);
        if let Some(rx) = &self.standalone.crawl_rx {
            match rx.try_recv() {
                Ok(msg) => {
                    self.standalone.crawl_rx = None;
                    self.standalone.adopt_assets_and_profiles_fingerprint();
                    self.system(msg);
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.standalone.crawl_rx = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(std::time::Duration::from_millis(250));
                }
            }
        }
        if self.standalone.export_rx.is_some() {
            // Keep the notice in step with the actual phase: the
            // crawling text shows only while the re-crawl runs.
            let want = if self.standalone.export_crawling.load(Ordering::SeqCst) {
                "Crawling assets, then exporting…"
            } else {
                "Exporting your game!"
            };
            if matches!(
                self.standalone.notice.as_deref(),
                Some("Crawling assets, then exporting…") | Some("Exporting your game!")
            ) && self.standalone.notice.as_deref() != Some(want)
            {
                self.standalone.notice = Some(want.into());
            }
        }
        if let Some(rx) = &self.standalone.export_rx {
            match rx.try_recv() {
                Ok(Ok(msg)) => {
                    self.standalone.export_rx = None;
                    self.standalone.export_crawling.store(false, Ordering::SeqCst);
                    self.standalone.adopt_assets_and_profiles_fingerprint();
                    self.standalone.notice = Some(msg.clone());
                    self.system(msg);
                }
                Ok(Err(e)) => {
                    self.standalone.export_rx = None;
                    self.standalone.export_crawling.store(false, Ordering::SeqCst);
                    self.standalone.notice = Some(format!("Export failed: {e}"));
                    self.error(format!("Export failed: {e}"));
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.standalone.export_rx = None;
                    self.standalone.export_crawling.store(false, Ordering::SeqCst);
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(std::time::Duration::from_millis(200));
                }
            }
        }
        self.asset_server_window(ctx);
        self.disclaimer_window(ctx);
        self.export_profiles_window(ctx);
        self.local_team_window(ctx);
    }

    fn asset_server_window(&mut self, ctx: &egui::Context) {
        if !self.standalone.asset_open {
            return;
        }
        let mut open = true;
        let mut action: Option<&str> = None;
        egui::Window::new("Asset Server")
            .collapsible(false)
            .resizable(false)
            .open(&mut open)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.set_width(460.0);
                ui.label(
                    "Alternative asset-delivery prefix. Every asset request appends \
                     just the asset id, e.g. http://localhost:8000/v1/asset?id=",
                );
                ui.add_space(6.0);
                ui.add(
                    egui::TextEdit::singleline(&mut self.standalone.asset_text)
                        .desired_width(f32::INFINITY),
                );
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button("Cancel").clicked() {
                        action = Some("cancel");
                    }
                    if ui.button("Reset to default").clicked() {
                        action = Some("reset");
                    }
                    if ui.button("Confirm").clicked() {
                        action = Some("confirm");
                    }
                });
            });
        match action {
            Some("cancel") => self.standalone.asset_open = false,
            Some("reset") => {
                match reset_asset_server_config() {
                    Ok(cfg) => {
                        rustudio_core::assets::set_asset_server_prefix(cfg.prefix);
                        self.system("Asset Server reset to the official default")
                    }
                    Err(e) => self.error(format!("Asset Server: {e}")),
                }
                self.standalone.asset_open = false;
            }
            Some("confirm") => {
                let text = self.standalone.asset_text.trim().to_string();
                let cfg = AssetServerConfig {
                    prefix: (!text.is_empty() && text != DEFAULT_ASSET_SERVER_PREFIX)
                        .then_some(text),
                };
                match save_asset_server_config(&cfg) {
                    Ok(()) => {
                        rustudio_core::assets::set_asset_server_prefix(cfg.prefix.clone());
                        self.system(match &cfg.prefix {
                        Some(p) => format!("Asset Server prefix set to {p}"),
                        None => "Asset Server uses the official default".into(),
                        })
                    }
                    Err(e) => self.error(format!("Asset Server: {e}")),
                }
                self.standalone.asset_open = false;
            }
            _ => {}
        }
        if !open {
            self.standalone.asset_open = false;
        }
    }

    fn disclaimer_window(&mut self, ctx: &egui::Context) {
        if !self.standalone.disclaimer_open {
            return;
        }
        let started = *self
            .standalone
            .disclaimer_started
            .get_or_insert_with(Instant::now);
        let delay = std::time::Duration::from_secs(DISCLAIMER_DELAY_SECS as u64);
        let remaining = delay.saturating_sub(started.elapsed());
        let mut acknowledged = false;
        egui::Window::new("Export to Standalone")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.set_width(520.0);
                ui.add(egui::Label::new(DISCLAIMER_TEXT).wrap());
                ui.add_space(12.0);
                let label = if remaining.is_zero() {
                    DISCLAIMER_BUTTON.to_string()
                } else {
                    format!(
                        "{} ({}s)",
                        DISCLAIMER_BUTTON,
                        remaining.as_secs() + 1
                    )
                };
                if ui
                    .add_enabled(remaining.is_zero(), egui::Button::new(label))
                    .clicked()
                {
                    acknowledged = true;
                }
            });
        if remaining.is_zero() {
            // no repaint needed
        } else {
            ctx.request_repaint_after(std::time::Duration::from_millis(200));
        }
        if acknowledged {
            self.standalone.disclaimer_open = false;
            self.standalone.disclaimer_started = None;
            self.standalone.disclaimer_acknowledged = true;
            self.standalone.persist_disclaimer();
            self.standalone.export_open = true;
        }
    }

    fn export_profiles_window(&mut self, ctx: &egui::Context) {
        if !self.standalone.export_open {
            return;
        }
        self.standalone_ensure_profiles();
        let offline = self.standalone.offline.as_ref().map(|proj| ExportProfilesOffline {
            root: proj.root.display().to_string(),
            places: proj.places.len(),
        });
        let outcome = show_export_profiles_window(
            ctx,
            &mut self.standalone.profiles,
            &mut self.standalone.selected,
            offline.as_ref(),
            self.standalone.notice.as_deref(),
            self.standalone.export_rx.is_some(),
            self.standalone.export_crawling.load(Ordering::SeqCst),
        );
        if outcome.changed {
            self.standalone.persist();
        }
        if outcome.closed {
            self.standalone.export_open = false;
        }
        let pick = outcome.pick;
        let do_export = outcome.export;
        if let Some(purpose) = pick {
            use crate::file_dialog::Kind;
            let (d, kind) = match purpose {
                crate::file_dialog::Purpose::ExportIcon => (
                    rfd::AsyncFileDialog::new()
                        .set_title("Game icon")
                        .add_filter("Image", &["png", "jpg", "jpeg"]),
                    Kind::PickFile,
                ),
                crate::file_dialog::Purpose::ExportTemplate => (
                    rfd::AsyncFileDialog::new().set_title("Export template"),
                    Kind::PickFile,
                ),
                _ => (rfd::AsyncFileDialog::new(), Kind::PickFolder),
            };
            self.dialogs.start(purpose, d, kind);
        }
        if do_export {
            self.standalone_start_export(ctx);
        }
    }


    pub fn standalone_export_path_picked(
        &mut self,
        purpose: &crate::file_dialog::Purpose,
        path: PathBuf,
    ) {
        self.standalone_ensure_profiles();
        let sel = self.standalone.selected;
        let p = &mut self.standalone.profiles[sel];
        match purpose {
            crate::file_dialog::Purpose::ExportIcon => {
                p.icon_path = path.display().to_string()
            }
            crate::file_dialog::Purpose::ExportTemplate => {
                p.template_path = path.display().to_string()
            }
            crate::file_dialog::Purpose::ExportOutputDir => {
                p.output_dir = path.display().to_string()
            }
            crate::file_dialog::Purpose::ExportContentsDir => {
                p.contents_dir = path.display().to_string()
            }
            _ => return,
        }
        self.standalone.persist();
    }

    fn standalone_start_export(&mut self, ctx: &egui::Context) {
        if self.standalone.export_rx.is_some() {
            return;
        }
        self.standalone_ensure_profiles();
        if self.standalone.offline.is_none() {
            let msg = "Export to Standalone needs an offline project:                        use File > Save as Offline Project first, then export from it.";
            self.standalone.notice = Some(msg.into());
            self.warn(msg);
            return;
        }
        let draft = self.standalone.profiles[self.standalone.selected].clone();
        // Bundled templates live in templates/ beside the studio exe
        // (windows-client.exe, linux-server, mac-client,
        // android-client.apk, catalogued in templates.json); an
        // explicit template path overrides them. A template this
        // package did not build reports its recorded reason plus the
        // build script, not a bare file-not-found.
        let profile = draft.to_export_profile();
        let template_path = if draft.template_path.trim().is_empty() {
            let templates_dir = std::env::current_exe()
                .ok()
                .and_then(|exe| exe.parent().map(|dir| dir.join("templates")));
            match templates_dir {
                Some(dir) => {
                    match bundled_template_path(&dir, profile.platform, profile.template) {
                        Ok(path) => path,
                        Err(e) => {
                            self.standalone.notice = Some(e);
                            return;
                        }
                    }
                }
                None => {
                    self.standalone.notice = Some(
                        "Choose an export template first (no bundled template found beside the studio)."
                            .into(),
                    );
                    return;
                }
            }
        } else {
            PathBuf::from(draft.template_path.trim())
        };
        if draft.output_dir.trim().is_empty() {
            self.standalone.notice = Some("Choose an output folder first.".into());
            return;
        }
        // Make sure the place on disk is what is on screen.
        if self.game.doc.dirty() {
            self.save();
            if self.game.doc.dirty() {
                self.standalone.notice =
                    Some("Save the place first, then export.".into());
                return;
            }
        }
        let current_place = self.game.doc.path.clone().map(|path| {
            let id = self
                .game
                .doc
                .cloud
                .as_ref()
                .map(|o| o.place_id)
                .filter(|&id| id != 0)
                .or_else(|| {
                    path.file_stem()
                        .and_then(|s| s.to_str())
                        .and_then(|s| s.parse::<u64>().ok())
                })
                .unwrap_or(1);
            (id, path)
        });
        let request = ExportRequest {
            profile,
            project_root: self.standalone.offline.as_ref().map(|p| p.root.clone()),
            current_place,
            template_path,
            output_dir: PathBuf::from(draft.output_dir.trim()),
            contents_dir: if draft.contents_dir.trim().is_empty() {
                // Default: the whole Studio contents root (content/ +
                // ExtraContent/ + PlatformContent/), so the standalone
                // runs fully offline.
                studio_contents_root()
            } else {
                Some(PathBuf::from(draft.contents_dir.trim()))
            },
            extra_asset_dirs: self
                .standalone
                .offline
                .as_ref()
                .map(|p| vec![p.root.join("assets")])
                .unwrap_or_default(),
            session_key: Some(session_payload_key()),
            // Filled in on the export thread for Android (key
            // generation may run keytool); None otherwise.
            android_signing: None,
        };
        // "Re-crawl on export" (off by default) gates the export
        // crawl. On: crawl referenced assets before packing, so the
        // export packs anything only held in memory/cache
        // (StarterCharacter included) — but ids already in the
        // project's assets/ are skipped, not re-requested (unlike
        // project creation and the manual Re-crawl, which force
        // every id). Off: pack the assets already crawled into the
        // project (extra_asset_dirs above); memory/textures are left
        // alone too.
        // Implicit terrain packs are engine assets, not project
        // assets: always crawl the missing ones (present ones are
        // skipped, no request) even with Re-crawl off, or the
        // standalone draws terrain white.
        let crawl_ids = if draft.recrawl_on_export {
            self.standalone_project_asset_ids()
        } else {
            self.standalone_terrain_asset_ids()
        };
        let crawling = !crawl_ids.is_empty();
        if crawling && draft.recrawl_on_export {
            self.game.assets.trim_memory();
            self.game.textures.evict_all_loose();
        }
        let (tx, rx) = channel();
        self.standalone.export_rx = Some(rx);
        // Raised by the export thread only around the crawl
        // itself, so the crawling text never shows while signing
        // or packing.
        self.standalone
            .export_crawling
            .store(false, Ordering::SeqCst);
        self.standalone.notice = Some("Exporting your game!".into());
        let export_crawling = self.standalone.export_crawling.clone();
        let ctx = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("standalone-export".into())
            .spawn(move || {
                let mut request = request;
                if request.profile.platform == TargetPlatform::Android {
                    let signing = standalone_signing_dir()
                        .ok_or_else(|| {
                            "no studio data directory for the Android signing key"
                                .to_string()
                        })
                        .and_then(|dir| ensure_android_signing_key(&dir))
                        .map(|info| AndroidSigning::from(&info));
                    match signing {
                        Ok(signing) => request.android_signing = Some(signing),
                        Err(e) => {
                            export_crawling.store(false, Ordering::SeqCst);
                            let _ = tx.send(Err(e));
                            ctx.request_repaint();
                            return;
                        }
                    }
                }
                let crawl = crawling.then(|| {
                    export_crawling.store(true, Ordering::SeqCst);
                    ctx.request_repaint();
                    rustudio_core::assets::export_crawl_assets(&crawl_ids)
                });
                // Crawl phase over (or never ran): the busy label
                // switches to "Exporting your game!" for packing.
                export_crawling.store(false, Ordering::SeqCst);
                ctx.request_repaint();
                let result = export_standalone(&request).map(|report| {
                    let mut msg = format!(
                        "Export finished: {} ({} place(s), {} asset(s){})",
                        report.exe_path.display(),
                        report.places_packed,
                        report.assets_packed,
                        if report.single_file { ", single file" } else { "" }
                    );
                    if let Some(crawl) = &crawl {
                        msg.push_str(&format!(
                            "\nAsset crawl: {} requested, {} cached, {} already in project (skipped), {} failed",
                            crawl.requested,
                            crawl.cached,
                            crawl.skipped,
                            crawl.failed.len()
                        ));
                        for (id, e) in crawl.failed.iter().take(5) {
                            msg.push_str(&format!("\n  asset {id}: {e}"));
                        }
                    }
                    for w in &report.warnings {
                        msg.push_str(&format!("\nWarning: {w}"));
                    }
                    msg
                });
                let _ = tx.send(result);
                ctx.request_repaint();
            });
        if let Err(e) = spawned {
            self.standalone.export_rx = None;
            self.standalone
                .export_crawling
                .store(false, Ordering::SeqCst);
            self.error(format!("Export: could not start thread ({e})"));
        }
    }

    // -------------------------------------------------------- Project Tree

    /// The Project Tree panel (the old File Sync tab): the offline project's
    /// places and assets; click a place to open it, star = main scene.
    pub fn project_tree_panel_ui(&mut self, ui: &mut egui::Ui) {
        self.file_sync.last_panel_frame = ui.ctx().cumulative_frame_nr();
        self.standalone_refresh_offline(false);
        ui.spacing_mut().item_spacing = egui::Vec2::new(6.0, 6.0);
        egui::Frame::NONE
            .inner_margin(egui::Margin::symmetric(10, 10))
            .show(ui, |ui| {
                ui.strong("Project Tree");
                let Some(proj) = self.standalone.offline.clone() else {
                    ui.label(
                        "No offline project is open. Use File > Save as Offline \
                         Project, or open a folder containing offline-project.json.",
                    );
                    if ui.button("Save as Offline Project…").clicked() {
                        self.standalone_save_as_offline_project();
                    }
                    return;
                };
                ui.label(proj.root.display().to_string());
                ui.separator();
                ui.strong("Places");
                let current = self.game.doc.path.clone();
                let mut open_place: Option<PathBuf> = None;
                let mut set_main: Option<u64> = None;
                for entry in &proj.places {
                    let place = proj.root.join(&entry.file_name);
                    let name = entry.file_name.clone();
                    let id = Some(entry.place_id);
                    let is_main = proj.main_place_id == entry.place_id;
                    let is_current = current.as_deref() == Some(place.as_path());
                    ui.horizontal(|ui| {
                        let star = if is_main { "★" } else { "☆" };
                        if ui
                            .add_enabled(id.is_some(), egui::Button::new(star))
                            .on_hover_text("Set as main scene (the place the standalone starts in)")
                            .clicked()
                        {
                            set_main = id;
                        }
                        if ui
                            .selectable_label(is_current, &name)
                            .on_hover_text("Open this place")
                            .clicked()
                            && !is_current
                        {
                            open_place = Some(place);
                        }
                        if is_main {
                            ui.label("(main scene)");
                        }
                    });
                }
                ui.label(
                    "Tip: Explorer > right-click > Set Current Place as Main Scene \
                     does the same for the open place.",
                );
                ui.separator();
                ui.horizontal(|ui| {
                    ui.strong("Assets");
                    if ui
                        .add_enabled(
                            self.standalone.crawl_rx.is_none(),
                            egui::Button::new("Re-crawl all assets"),
                        )
                        .on_hover_text(
                            "Unload and re-request every referenced asset,                              caching successful responses into assets/",
                        )
                        .clicked()
                    {
                        self.standalone_start_crawl(false, "manual re-crawl");
                    }
                    if self.standalone.crawl_rx.is_some() {
                        ui.spinner();
                    }
                });
                let assets_dir = proj.root.join("assets");
                match std::fs::read_dir(&assets_dir) {
                    Ok(entries) => {
                        let mut names: Vec<String> = entries
                            .flatten()
                            .map(|e| e.file_name().to_string_lossy().into_owned())
                            .collect();
                        names.sort();
                        if names.is_empty() {
                            ui.label("(assets/ is empty; fetched assets are cached here)");
                        }
                        egui::ScrollArea::vertical()
                            .id_salt("project_tree_assets")
                            .show(ui, |ui| {
                                for n in names.iter().take(500) {
                                    ui.label(n);
                                }
                                if names.len() > 500 {
                                    ui.label(format!("… and {} more", names.len() - 500));
                                }
                            });
                    }
                    Err(_) => {
                        ui.label("(no assets/ folder yet)");
                    }
                }
                if let Some(id) = set_main {
                    self.standalone_set_main_scene(id);
                }
                if let Some(place) = open_place {
                    if self.game.doc.dirty() {
                        self.warn(
                            "Save the current place before switching places in the project",
                        );
                    } else {
                        self.open_path(place);
                        self.standalone_refresh_offline(true);
                    }
                }
            });
    }

    // ---------------------------------------------------- Local Team Create

    fn local_team_window(&mut self, ctx: &egui::Context) {
        if !self.standalone.local_open {
            return;
        }
        let mut open = true;
        let mut do_host = false;
        let mut do_join = false;
        let mut do_stop = false;
        let mut do_send = false;
        egui::Window::new("Local Team Create")
            .collapsible(false)
            .resizable(false)
            .open(&mut open)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.set_width(420.0);
                ui.label(
                    "Edit together over your own network — no Roblox Team Create. \
                     The host shares the open place; edits sync to everyone \
                     (whole-place sync, last writer wins).",
                );
                ui.add_space(8.0);
                if let Some(team) = &self.standalone.team {
                    ui.strong(&team.label);
                    if !self.standalone.team_status.is_empty() {
                        ui.label(self.standalone.team_status.clone());
                    }
                    ui.horizontal(|ui| {
                        if ui.button("Send current place now").clicked() {
                            do_send = true;
                        }
                        if ui.button("Stop session").clicked() {
                            do_stop = true;
                        }
                    });
                } else {
                    ui.strong("Host local session");
                    ui.horizontal(|ui| {
                        ui.label("Port");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.standalone.host_port)
                                .desired_width(90.0),
                        );
                        if ui.button("Start hosting").clicked() {
                            do_host = true;
                        }
                    });
                    ui.add_space(8.0);
                    ui.strong("Join local session");
                    ui.horizontal(|ui| {
                        ui.label("Host");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.standalone.join_addr)
                                .hint_text("192.168.1.10:53641")
                                .desired_width(200.0),
                        );
                        if ui.button("Join").clicked() {
                            do_join = true;
                        }
                    });
                    if !self.standalone.team_status.is_empty() {
                        ui.label(self.standalone.team_status.clone());
                    }
                }
            });
        if !open {
            self.standalone.local_open = false;
        }
        if do_host {
            self.standalone_team_host();
        }
        if do_join {
            self.standalone_team_join();
        }
        if do_stop {
            self.standalone_team_stop();
        }
        if do_send {
            self.standalone_team_send_now();
        }
    }

    fn team_display_name(&self) -> String {
        self.game
            .account
            .profile()
            .map(|p| p.name.clone())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| "Player".into())
    }

    fn current_place_bytes(&mut self) -> Option<(String, Vec<u8>)> {
        let name = self
            .game
            .doc
            .path
            .as_deref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "place.rbxl".into());
        match self.with_restored_anim_pose(|ed| ed.game.doc.encode_all(false)) {
            Ok(bytes) => Some((name, bytes)),
            Err(e) => {
                self.error(format!("Local Team Create: could not encode place ({e})"));
                None
            }
        }
    }

    fn standalone_team_host(&mut self) {
        let port: u16 = match self.standalone.host_port.trim().parse() {
            Ok(p) => p,
            Err(_) => {
                self.standalone.team_status = "Enter a valid port number.".into();
                return;
            }
        };
        let listener = match TcpListener::bind(("0.0.0.0", port)) {
            Ok(l) => l,
            Err(e) => {
                self.standalone.team_status = format!("Could not listen on port {port}: {e}");
                return;
            }
        };
        let _ = listener.set_nonblocking(true);
        let (tx, rx) = channel();
        let stop = Arc::new(AtomicBool::new(false));
        let writers: Arc<Mutex<Vec<TcpStream>>> = Arc::new(Mutex::new(Vec::new()));
        // The place snapshot handed to each new joiner; refreshed on send.
        let snapshot: Arc<Mutex<Option<(String, Vec<u8>)>>> = Arc::new(Mutex::new(
            self.current_place_bytes(),
        ));
        if let Some((_, bytes)) = snapshot.lock().ok().and_then(|s| s.clone()) {
            self.standalone.last_sent_hash = hash_bytes(&bytes);
        }
        {
            let stop = stop.clone();
            let writers = writers.clone();
            let snapshot = snapshot.clone();
            std::thread::Builder::new()
                .name("local-team-host".into())
                .spawn(move || {
                    while !stop.load(Ordering::Relaxed) {
                        match listener.accept() {
                            Ok((mut stream, addr)) => {
                                let _ = stream.set_nodelay(true);
                                if let Ok(mut w) = stream.try_clone() {
                                    if let Ok(snap) = snapshot.lock() {
                                        if let Some((name, bytes)) = &*snap {
                                            let _ = write_place(&mut w, name, bytes);
                                        }
                                    }
                                    if let Ok(mut ws) = writers.lock() {
                                        ws.push(w);
                                    }
                                }
                                let _ = tx.send(TeamMsg::Status(format!("{addr} joined")));
                                let tx2 = tx.clone();
                                let relay = writers.clone();
                                std::thread::spawn(move || {
                                    read_frames(stream, addr.to_string(), tx2, Some(relay))
                                });
                            }
                            Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                                std::thread::sleep(std::time::Duration::from_millis(100));
                            }
                            Err(_) => break,
                        }
                    }
                })
                .ok();
        }
        self.standalone.team = Some(TeamSession {
            rx,
            stop,
            writers,
            label: format!("Hosting on port {port} — joiners connect to <your IP>:{port}"),
            hosting: true,
        });
        self.standalone.team_status = "Waiting for joiners…".into();
        self.standalone.last_seen_revision = self.game.doc.place_revision;
        self.system(format!("Local Team Create: hosting on port {port}"));
    }

    fn standalone_team_join(&mut self) {
        let addr = self.standalone.join_addr.trim().to_string();
        if addr.is_empty() {
            self.standalone.team_status = "Enter the host's ip:port.".into();
            return;
        }
        let stream = match TcpStream::connect(&addr) {
            Ok(s) => s,
            Err(e) => {
                self.standalone.team_status = format!("Could not connect to {addr}: {e}");
                return;
            }
        };
        let _ = stream.set_nodelay(true);
        let mut writer = match stream.try_clone() {
            Ok(w) => w,
            Err(e) => {
                self.standalone.team_status = format!("Could not connect to {addr}: {e}");
                return;
            }
        };
        let _ = writer.write_all(format!("HELLO {}\n", self.team_display_name()).as_bytes());
        let (tx, rx) = channel();
        let stop = Arc::new(AtomicBool::new(false));
        let writers = Arc::new(Mutex::new(vec![writer]));
        std::thread::Builder::new()
            .name("local-team-join".into())
            .spawn(move || read_frames(stream, addr.clone(), tx, None))
            .ok();
        self.standalone.team = Some(TeamSession {
            rx,
            stop,
            writers,
            label: format!("Joined {}", self.standalone.join_addr.trim()),
            hosting: false,
        });
        self.standalone.team_status = "Connected; waiting for the host's place…".into();
        self.standalone.last_seen_revision = self.game.doc.place_revision;
    }

    fn standalone_team_stop(&mut self) {
        if let Some(team) = self.standalone.team.take() {
            team.stop.store(true, Ordering::Relaxed);
            if let Ok(mut ws) = team.writers.lock() {
                for w in ws.iter_mut() {
                    let _ = w.shutdown(std::net::Shutdown::Both);
                }
                ws.clear();
            }
            self.standalone.team_status = "Session stopped.".into();
            self.info("Local Team Create session stopped");
        }
    }

    fn standalone_team_send_now(&mut self) {
        let Some((name, bytes)) = self.current_place_bytes() else {
            return;
        };
        self.standalone.last_sent_hash = hash_bytes(&bytes);
        if let Some(team) = &self.standalone.team {
            if let Ok(mut ws) = team.writers.lock() {
                ws.retain_mut(|w| write_place(w, &name, &bytes).is_ok());
                self.standalone.team_status =
                    format!("Sent the current place to {} peer(s)", ws.len());
            }
        }
        self.standalone.dirty_since = None;
    }

    /// Poll the session; apply incoming places; broadcast local edits
    /// (debounced ~1s after the last change).
    fn standalone_team_tick(&mut self, ctx: &egui::Context) {
        if self.standalone.team.is_none() {
            return;
        }
        let mut msgs = Vec::new();
        if let Some(team) = &self.standalone.team {
            while let Ok(m) = team.rx.try_recv() {
                msgs.push(m);
            }
        }
        for msg in msgs {
            match msg {
                TeamMsg::Status(s) => {
                    self.standalone.team_status = s.clone();
                    self.info(format!("Local Team Create: {s}"));
                }
                TeamMsg::Error(e) => {
                    self.standalone.team_status = e.clone();
                    self.error(format!("Local Team Create: {e}"));
                }
                TeamMsg::Place { from, name, bytes } => {
                    let h = hash_bytes(&bytes);
                    if h == self.standalone.last_sent_hash {
                        continue; // our own place relayed back
                    }
                    match rustudio_core::doc::Document::from_place_bytes(&bytes, name.clone()) {
                        Ok(mut doc) => {
                            // Keep editing the same file, if any.
                            doc.path = self.game.doc.path.clone();
                            self.set_document(doc);
                            self.start.visible = false;
                            self.standalone.last_sent_hash = h;
                            self.standalone.last_seen_revision =
                                self.game.doc.place_revision;
                            self.standalone.dirty_since = None;
                            self.standalone.team_status =
                                format!("Received {name} from {from}");
                            self.info(format!(
                                "Local Team Create: received {name} from {from}"
                            ));
                        }
                        Err(e) => self.error(format!(
                            "Local Team Create: could not open place from {from} ({e})"
                        )),
                    }
                }
            }
        }
        // Broadcast local edits, debounced.
        let rev = self.game.doc.place_revision;
        if rev != self.standalone.last_seen_revision {
            self.standalone.last_seen_revision = rev;
            self.standalone.dirty_since = Some(Instant::now());
        }
        if let Some(since) = self.standalone.dirty_since {
            if since.elapsed() >= std::time::Duration::from_secs(1) {
                if self.game.play.is_none() {
                    self.standalone_team_send_now();
                } else {
                    self.standalone.dirty_since = None;
                }
            } else {
                ctx.request_repaint_after(std::time::Duration::from_millis(250));
            }
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(500));
    }
}

#[cfg(test)]
mod tests {
    use super::{
        export_profiles_fields_height, export_profiles_size, unique_duplicate_profile_name,
        ProfileDraft, EXPORT_NOTE_AFTER, EXPORT_NOTE_BEFORE, EXPORT_NOTE_BOLD,
    };
    use rustudio_standalone::{TargetPlatform, TemplateKind};

    #[test]
    fn profile_draft_platform_rules_and_migration() {
        // Old export-profiles.json (Windows/Linux era, no bundle_id).
        // A stored main_place_id override is ignored on load; the
        // main scene comes from the offline project.
        let mut draft: ProfileDraft = serde_json::from_str(
            r#"{"platform":"Linux","template":"Server","main_place_id":"22"}"#,
        )
        .unwrap();
        assert_eq!(draft.to_export_profile().main_place_id, 0);
        assert_eq!(draft.bundle_id, "");
        assert!(!draft.enforce_mandatory_protection());
        let profile = draft.to_export_profile();
        assert_eq!(profile.platform, TargetPlatform::Linux);
        assert_eq!(profile.template, TemplateKind::Server);

        // Mac/Android drafts: Server coerced to Client and
        // single-file forced on load/migration and at conversion.
        for platform in ["Mac", "Android"] {
            let mut draft: ProfileDraft = serde_json::from_str(&format!(
                r#"{{"platform":"{platform}","template":"Server","single_file":false}}"#
            ))
            .unwrap();
            assert!(draft.enforce_mandatory_protection(), "{platform}");
            assert_eq!(draft.template, "Client");
            assert!(draft.single_file);
            let profile = draft.to_export_profile();
            assert_eq!(profile.template, TemplateKind::Client);
            assert!(profile.single_file);
        }

        // A draft saved while the Web platform existed loads and
        // migrates to Windows (rewritten on save), keeping its
        // Client template and single-file setting.
        let mut draft: ProfileDraft = serde_json::from_str(concat!(
            r#"{"platform":"Web","template":"Client","single_file":true,"#,
            r#""template_path":"templates/web"#,
            r#"-client"}"#
        ))
        .unwrap();
        assert!(draft.enforce_mandatory_protection());
        assert_eq!(draft.platform, "Windows");
        assert_eq!(draft.template_path, "", "stale Web template path cleared");
        for alias in ["html", "wasm", " web "] {
            let mut draft: ProfileDraft =
                serde_json::from_str(&format!(r#"{{"platform":"{alias}"}}"#)).unwrap();
            assert!(draft.enforce_mandatory_protection(), "{alias}");
            assert_eq!(draft.platform, "Windows", "{alias}");
        }
        let profile = draft.to_export_profile();
        assert_eq!(profile.platform, TargetPlatform::Windows);
        assert_eq!(profile.template, TemplateKind::Client);
        assert!(profile.single_file);
    }

    #[test]
    fn duplicate_name_is_copy_when_free() {
        assert_eq!(
            unique_duplicate_profile_name("Windows Client", &["Windows Client"]),
            "Windows Client copy"
        );
        assert_eq!(unique_duplicate_profile_name("Solo", &[]), "Solo copy");
    }

    #[test]
    fn duplicate_name_numbers_past_collisions() {
        assert_eq!(
            unique_duplicate_profile_name("X", &["X", "X copy"]),
            "X copy 2"
        );
        assert_eq!(
            unique_duplicate_profile_name("X", &["X", "X copy", "X copy 2"]),
            "X copy 3"
        );
        // A gap is reused rather than skipping to the end.
        assert_eq!(
            unique_duplicate_profile_name("X", &["X", "X copy", "X copy 3"]),
            "X copy 2"
        );
        // Duplicating a copy stacks another "copy".
        assert_eq!(
            unique_duplicate_profile_name("X copy", &["X", "X copy"]),
            "X copy copy"
        );
    }

    #[test]
    fn duplicate_name_falls_back_for_blank_name() {
        assert_eq!(unique_duplicate_profile_name("", &[""]), "Profile copy");
        assert_eq!(
            unique_duplicate_profile_name("  ", &["Profile copy"]),
            "Profile copy 2"
        );
    }
    #[test]
    fn recrawl_on_export_defaults_off_and_persists() {
        // New profiles and old export-profiles.json without the
        // field both load with re-crawl off.
        assert!(!ProfileDraft::default().recrawl_on_export);
        let draft: ProfileDraft =
            serde_json::from_str(r#"{"platform":"Windows"}"#).unwrap();
        assert!(!draft.recrawl_on_export);
        assert!(!draft.to_export_profile().recrawl_on_export);
        // Opting in round-trips through the persisted JSON and into
        // the export profile.
        let draft: ProfileDraft =
            serde_json::from_str(r#"{"recrawl_on_export":true}"#).unwrap();
        assert!(draft.recrawl_on_export);
        assert!(draft.to_export_profile().recrawl_on_export);
        let text = serde_json::to_string(&draft).unwrap();
        let back: ProfileDraft = serde_json::from_str(&text).unwrap();
        assert!(back.recrawl_on_export);
    }

    #[test]
    fn block_user_id_1_defaults_on_and_persists() {
        // New profiles and old export-profiles.json without the
        // field both load with Block UserId 1 on.
        assert!(ProfileDraft::default().block_user_id_1);
        let draft: ProfileDraft =
            serde_json::from_str(r#"{"platform":"Windows"}"#).unwrap();
        assert!(draft.block_user_id_1);
        assert!(draft.to_export_profile().block_user_id_1);
        // Opting out round-trips through the persisted JSON and
        // into the export profile.
        let draft: ProfileDraft =
            serde_json::from_str(r#"{"block_user_id_1":false}"#).unwrap();
        assert!(!draft.block_user_id_1);
        assert!(!draft.to_export_profile().block_user_id_1);
        let text = serde_json::to_string(&draft).unwrap();
        let back: ProfileDraft = serde_json::from_str(&text).unwrap();
        assert!(!back.block_user_id_1);
    }

    #[test]
    fn sleep_places_defaults_on_and_persists() {
        // New profiles and old export-profiles.json without the
        // field both load with Sleep Places on.
        assert!(ProfileDraft::default().sleep_places);
        let draft: ProfileDraft =
            serde_json::from_str(r#"{"platform":"Windows","template":"Server"}"#).unwrap();
        assert!(draft.sleep_places);
        assert!(draft.to_export_profile().sleep_places);
        // Opting out round-trips through the persisted JSON and
        // into the export profile.
        let draft: ProfileDraft =
            serde_json::from_str(r#"{"template":"Server","sleep_places":false}"#).unwrap();
        assert!(!draft.sleep_places);
        assert!(!draft.to_export_profile().sleep_places);
        let text = serde_json::to_string(&draft).unwrap();
        let back: ProfileDraft = serde_json::from_str(&text).unwrap();
        assert!(!back.sleep_places);
    }

    #[test]
    fn export_preservation_note_is_exact() {
        // Spelling/punctuation intentional; do not "fix".
        assert_eq!(
            format!("{EXPORT_NOTE_BEFORE}{EXPORT_NOTE_BOLD}{EXPORT_NOTE_AFTER}"),
            "Places are always embedded, scripts always bytecode-compiled, and the payload always encrypted / obfuscated. The idea is that you preserve your games privately and share it with close friends or burn it in physical media without the use of the roblox cloud service while keeping your code safe and sound as the rbxl file is obfuscated as stated, but UNDER NO CIRCUMTANCES put it in public places to download, or attempt to monetize from it. Exports are meant for game preservation and will copy the contents folder for 100% offline fuctionality, the contents folder by default is the one studio downloaded on first boot from Roblox CDN, due to this you cannot share your game publicly as this is roblox material. (And if you think you can just fork this and make a version where content always get downloaded on standalone startup, please dont. Its still a Roblox place under the hood, you can only publicly distribute or monetize your game in the official platform, please discontinue the use of this software if this are your intentions, THE CREATOR OF RUSTUDIO AND THE OWNER OF THE STANDALONIZATION FORK ARE NOT RESPONSIBLE FOR MISUSE OF THE SOFTWARE. YOU HAVE BEEN WARNED.)"
        );
    }

    #[test]
    fn export_profiles_window_fits_screen_without_blank_sea() {
        for (w, h) in [(1920.0, 1080.0), (1280.0, 720.0), (800.0, 600.0), (640.0, 480.0)] {
            let size = export_profiles_size(w, h);
            assert!(size[0] <= w - 40.0, "width must fit {w}x{h}: {size:?}");
            assert!(size[1] <= h - 40.0, "height must fit {w}x{h}: {size:?}");
            // No blank sea: the fixed height stays near the content
            // (16 field rows + Options + footer), and the fields
            // budget plus the pinned reserves never exceeds it, so
            // the content minimum cannot grow the window offscreen.
            assert!(size[1] <= 646.0, "height {size:?} for {w}x{h}");
            let fields = export_profiles_fields_height(size[1], 0.0, 0.0);
            assert!(fields + 386.0 <= size[1] + 0.5, "{w}x{h} fields {fields}");
            assert!(fields >= 40.0, "{w}x{h} fields {fields}");
        }
        // Default screen: fields + Options + footer fit un-scrolled.
        assert_eq!(export_profiles_size(1920.0, 1080.0), [840.0, 646.0]);
        assert_eq!(export_profiles_fields_height(646.0, 0.0, 0.0), 260.0);
        // Short screen: fields shrink and scroll, footer stays.
        assert_eq!(export_profiles_size(800.0, 600.0), [760.0, 560.0]);
        assert_eq!(export_profiles_fields_height(560.0, 15.0, 0.0), 159.0);
        // A notice shrinks the fields, never the pinned sections.
        assert_eq!(export_profiles_fields_height(560.0, 15.0, 52.0), 107.0);
    }
}
