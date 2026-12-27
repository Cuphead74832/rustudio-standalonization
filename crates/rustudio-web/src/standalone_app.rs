//! Web standalone shell: an exported game booting from its payload
//! in the browser (single-file `.html`, wasm + payload embedded).
//!
//! When the page carries a standalone payload, `main` boots this
//! instead of the studio: joinscript-style menu (Play and Connect
//! greyed out — a browser tab cannot host or join; Play Offline and
//! Config work), offline Play only, assets served from the payload's
//! bundled contents/gameasseting in memory, `RunService:IsStudio()`
//! false, no studio panels. DataStore savefiles and the Config
//! (including the generated 10-digit UserId) persist in IndexedDB.
//! A payload that fails to decode shows a standalone error screen;
//! it never falls back to the studio.

use std::sync::Arc;

use rustudio_core::time::Instant;
use rustudio_engine::runtime::RunMode;
use rustudio_player::game::Game;
use rustudio_standalone::{Payload, StandaloneStorage, TeleportMode};

use crate::standalone_storage::IndexedDbStorage;

#[derive(Clone, serde::Serialize, serde::Deserialize, Default)]
#[serde(default)]
struct Config {
    username: String,
    display_name: String,
    user_id: i64,
    generated_user_id: i64,
}

const CONFIG_KEY: &str = "config.json";
const GENERATED_USER_ID_MIN: i64 = 1_000_000_000;
const GENERATED_USER_ID_MAX: i64 = 9_999_999_999;

fn is_generated_user_id(id: i64) -> bool {
    (GENERATED_USER_ID_MIN..=GENERATED_USER_ID_MAX).contains(&id)
}

/// OS-random 10-digit UserId (Web Crypto; Math.random only if the
/// crypto API is somehow unavailable).
fn random_user_id() -> i64 {
    let span = (GENERATED_USER_ID_MAX - GENERATED_USER_ID_MIN + 1) as u64;
    let roll = web_crypto_u32().map_or_else(
        || (js_sys::Math::random() * span as f64) as u64,
        |v| u64::from(v) % span,
    );
    GENERATED_USER_ID_MIN + roll as i64
}

fn web_crypto_u32() -> Option<u32> {
    let window = web_sys::window()?;
    let crypto = js_sys::Reflect::get(&window, &wasm_bindgen::JsValue::from_str("crypto")).ok()?;
    let get_random =
        js_sys::Reflect::get(&crypto, &wasm_bindgen::JsValue::from_str("getRandomValues")).ok()?;
    let get_random: js_sys::Function = wasm_bindgen::JsCast::dyn_into(get_random).ok()?;
    let buf = js_sys::Uint32Array::new_with_length(1);
    get_random.call1(&crypto, &buf).ok()?;
    Some(buf.get_index(0))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Screen {
    Menu,
    Config,
    InGame,
}

/// Serves the payload's bundled contents and assets from memory,
/// mirroring the native single-file runtime: contents into
/// `studio_vfs`, assets into the by-id dynamic store. Returns
/// (contents inserted, assets inserted).
fn install_memory_bundle(
    contents: Vec<(String, Vec<u8>)>,
    assets: Vec<(String, Vec<u8>)>,
) -> (usize, usize) {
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
    let mut inserted_assets = 0;
    for (name, bytes) in assets {
        if let Some(id) = bundled_asset_id(&name) {
            rustudio_core::studio_vfs::insert_rbx_asset(id, Arc::new(bytes));
            inserted_assets += 1;
        }
    }
    (inserted_contents, inserted_assets)
}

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

pub struct StandaloneWebApp {
    game: Game,
    game_name: String,
    creator: String,
    game_id: u64,
    main_place_id: u64,
    allow_multiplayer: bool,
    allow_config_identity: bool,
    default_identity: (String, String, i64),
    config: Config,
    storage: Arc<IndexedDbStorage>,
    screen: Screen,
    notice: Option<String>,
    loading: Option<String>,
    loading_since: Option<Instant>,
    loading_frames: u32,
    leaving: bool,
    cfg_username: String,
    cfg_display: String,
    cfg_user_id: String,
    icon_bytes: Option<Vec<u8>>,
    icon: Option<egui::TextureHandle>,
    icon_tried: bool,
    last_frame: Instant,
}

impl StandaloneWebApp {
    /// Enters standalone mode from a decoded payload. `storage` is
    /// the preloaded IndexedDB store for this game. Errors are
    /// standalone boot errors (the caller shows them, never the
    /// studio).
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        mut payload: Payload,
        storage: Arc<IndexedDbStorage>,
    ) -> Result<Self, String> {
        let profile = payload.manifest.profile.clone();
        let places: Vec<(u64, String, Vec<u8>)> = payload
            .places
            .iter()
            .map(|(entry, bytes)| (entry.place_id, entry.file_name.clone(), bytes.clone()))
            .collect();
        if places.is_empty() {
            return Err("standalone payload contains no places".into());
        }
        let main_place_id = if places
            .iter()
            .any(|(id, _, _)| *id == payload.manifest.main_place_id)
        {
            payload.manifest.main_place_id
        } else if places.iter().any(|(id, _, _)| *id == profile.main_place_id) {
            profile.main_place_id
        } else {
            places[0].0
        };
        let icon_bytes = payload.icon.clone().or_else(|| {
            payload
                .assets
                .iter()
                .chain(payload.contents.iter())
                .find(|(path, _)| {
                    let lower = path.to_ascii_lowercase();
                    lower.contains("icon")
                        && (lower.ends_with(".png")
                            || lower.ends_with(".jpg")
                            || lower.ends_with(".jpeg"))
                })
                .map(|(_, bytes)| bytes.clone())
        });

        // Assets only from the payload: bundled contents/gameasseting
        // serve from memory, and standalone-offline turns every
        // network fetch off (the dir is never created; a browser tab
        // has no filesystem to shadow the bundle).
        let (contents, assets) = install_memory_bundle(
            std::mem::take(&mut payload.contents),
            std::mem::take(&mut payload.assets),
        );
        log::info!(
            "standalone: serving {contents} contents file(s) and {assets} asset(s) from memory"
        );
        rustudio_core::assets::set_standalone_offline(Some(std::path::PathBuf::from(
            ".standalone-memory-only",
        )));
        rustudio_engine::standalone::set_standalone(
            rustudio_engine::standalone::StandaloneConfig {
                game_id: profile.game_id,
                place_ids: places.iter().map(|(id, _, _)| *id).collect(),
                teleport_mode: match profile.teleport_mode {
                    TeleportMode::HostTeleportsAll => {
                        rustudio_engine::standalone::TeleportMode::HostTeleportsAll
                    }
                    TeleportMode::LocalTeleport => {
                        rustudio_engine::standalone::TeleportMode::LocalTeleport
                    }
                    TeleportMode::MultiInstance => {
                        rustudio_engine::standalone::TeleportMode::MultiInstance
                    }
                },
                server_template: false,
            },
        );
        // DataStores persist in IndexedDB under the same savefile
        // names as on disk, lazily created on first write.
        {
            let load_storage = storage.clone();
            let save_storage = storage.clone();
            rustudio_engine::standalone::set_datastore_storage(
                Arc::new(move |key| load_storage.load(key)),
                Arc::new(move |key, bytes| save_storage.save(key, bytes)),
            );
        }

        let mut config: Config = storage
            .load(CONFIG_KEY)
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        // No profile default UserId: a generated 10-digit id,
        // persisted in the config so it is the same across launches.
        let default_user_id = if profile.default_user_id != 0 {
            profile.default_user_id
        } else if is_generated_user_id(config.generated_user_id) {
            config.generated_user_id
        } else {
            let id = random_user_id();
            config.generated_user_id = id;
            save_config(&storage, &config);
            id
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
        let default_identity = (username, display, default_user_id);
        let identity = config_identity(&config, profile.allow_config_identity, &default_identity);
        rustudio_player::standalone::set_web_standalone(identity.clone(), places);

        rustudio_engine::ti::install(&cc.egui_ctx);
        rustudio_engine::theme::apply(&cc.egui_ctx);
        cc.egui_ctx.options_mut(|o| o.quit_shortcuts.clear());
        let mut game = Game::new(cc.wgpu_render_state.clone());
        game.show_core_gui = true;
        game.allow_multi_window = false;

        let game_name = if profile.game_name.trim().is_empty() {
            "Game".to_string()
        } else {
            profile.game_name.clone()
        };
        if let Some(window) = web_sys::window() {
            if let Some(document) = window.document() {
                document.set_title(&game_name);
            }
        }
        log::info!("standalone: {game_name} menu (web, play offline only)");

        let mut app = Self {
            game,
            game_name,
            creator: profile.creator.clone(),
            game_id: profile.game_id,
            main_place_id,
            allow_multiplayer: profile.allow_multiplayer,
            allow_config_identity: profile.allow_config_identity,
            default_identity,
            config,
            storage,
            screen: Screen::Menu,
            notice: None,
            loading: None,
            loading_since: None,
            loading_frames: 0,
            leaving: false,
            cfg_username: identity.0,
            cfg_display: identity.1,
            cfg_user_id: identity.2.to_string(),
            icon_bytes,
            icon: None,
            icon_tried: false,
            last_frame: Instant::now(),
        };
        app.reset_doc(main_place_id);
        Ok(app)
    }

    fn identity(&self) -> (String, String, i64) {
        config_identity(
            &self.config,
            self.allow_config_identity,
            &self.default_identity,
        )
    }

    fn reset_doc(&mut self, place_id: u64) -> bool {
        match rustudio_player::standalone::place_document(place_id) {
            Some(doc) => {
                self.game.doc = doc;
                self.game.reset_place_caches();
                self.game.show_core_gui = true;
                self.game.allow_multi_window = false;
                true
            }
            None => false,
        }
    }

    fn show_loading(&mut self, text: &str) {
        if self.loading.is_none() {
            self.loading_since = Some(Instant::now());
            self.loading_frames = 0;
        }
        self.loading = Some(text.to_string());
    }

    fn clear_loading(&mut self) {
        self.loading = None;
        self.loading_since = None;
        self.loading_frames = 0;
    }

    fn start_offline(&mut self) {
        if !self.reset_doc(self.main_place_id) {
            self.notice = Some("Main place is missing from the standalone.".into());
            return;
        }
        rustudio_engine::play_teleport::set_arrival(None);
        let mut host = ();
        self.game.start_play(
            RunMode::Play,
            &mut host,
            false,
            Some((self.game_id, self.main_place_id)),
        );
        if self.game.is_playing() {
            self.screen = Screen::InGame;
            self.notice = None;
        } else {
            self.notice = Some("Could not start the game.".into());
        }
    }

    fn to_menu(&mut self) {
        let mut host = ();
        if self.game.is_playing() {
            self.game.stop_play(&mut host);
        }
        rustudio_engine::play_teleport::clear_request();
        rustudio_engine::play_teleport::set_in_flight(false);
        rustudio_engine::play_teleport::set_arrival(None);
        self.clear_loading();
        self.leaving = false;
        self.screen = Screen::Menu;
        self.reset_doc(self.main_place_id);
    }

    fn game_frame(&mut self, ctx: &egui::Context, dt: f32, shift: bool) {
        let mut host = ();
        if self.leaving {
            if !self.game.is_playing() {
                self.to_menu();
                return;
            }
        } else if self.game.leave_or_shutdown_requested() {
            // Graceful close: keep ticking while play_tick runs
            // BindToClose, then unload to the menu.
            self.leaving = true;
            self.show_loading("Leaving");
        } else if !self.game.is_playing() && self.loading.is_none() {
            self.to_menu();
            return;
        }
        let step = self.game.play_step(dt);
        self.game.pre_capture_focused_client_input(ctx);
        self.game.play_tick(ctx, step, &mut host, true, shift);
        if !self.leaving && self.game.poll_teleport() {
            // poll_teleport waited 500 ms with the loading screen up
            // (in_flight), past the 300 ms minimum; destination now.
            self.show_loading("Teleporting");
            self.game.stop_play(&mut host);
            self.game.start_play(RunMode::Play, &mut host, false, None);
            rustudio_engine::play_teleport::set_in_flight(false);
            self.clear_loading();
        } else if self.loading.is_some()
            && !self.leaving
            && !rustudio_engine::play_teleport::in_flight()
        {
            self.clear_loading();
        }
        self.game.drain_play_clients_for_render(None);
    }

    fn icon_texture(&mut self, ctx: &egui::Context) -> Option<egui::TextureHandle> {
        if !self.icon_tried {
            self.icon_tried = true;
            if let Some(bytes) = &self.icon_bytes {
                if let Ok(img) = image::load_from_memory(bytes) {
                    let rgba = img.to_rgba8();
                    let size = [rgba.width() as usize, rgba.height() as usize];
                    let color =
                        egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
                    self.icon = Some(ctx.load_texture(
                        "standalone-icon",
                        color,
                        egui::TextureOptions::LINEAR,
                    ));
                }
            }
        }
        self.icon.clone()
    }

    /// The shared game logo, same as the native menu/loading screen.
    fn draw_logo(&mut self, ui: &egui::Ui, rect: egui::Rect) -> f32 {
        let ctx = ui.ctx().clone();
        let painter = ui.painter().clone();
        let cx = rect.center().x;
        let icon_size = 150.0_f32.min(rect.height() * 0.24);
        let icon_center = egui::pos2(cx, rect.top() + rect.height() * 0.20);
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
                egui::Stroke::new(
                    2.0,
                    egui::Color32::from_rgba_unmultiplied(255, 255, 255, alpha),
                ),
            ));
        }
        if let Some(icon) = self.icon_texture(&ctx) {
            let icon_rect =
                egui::Rect::from_center_size(icon_center, egui::vec2(icon_size, icon_size));
            painter.image(
                icon.id(),
                icon_rect,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
        } else {
            let initial = self.game_name.chars().next().unwrap_or('?').to_string();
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
            &self.game_name,
            egui::FontId::proportional(44.0),
            egui::Color32::WHITE,
        );
        if !self.creator.trim().is_empty() {
            painter.text(
                egui::pos2(cx, name_y + 40.0),
                egui::Align2::CENTER_CENTER,
                format!("by {}", self.creator),
                egui::FontId::proportional(19.0),
                egui::Color32::from_gray(190),
            );
        }
        name_y
    }

    fn menu_frame(&mut self, ui: &mut egui::Ui) {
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
                // Greyed out and not clickable (web Play/Connect).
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
                egui::Button::new(
                    egui::RichText::new(label).size(20.0).color(egui::Color32::WHITE),
                )
                .fill(egui::Color32::from_gray(38))
                .stroke(egui::Stroke::new(1.0, egui::Color32::from_gray(90)))
                .corner_radius(8.0),
            )
            .clicked()
        };
        match self.screen {
            Screen::Menu => {
                if self.allow_multiplayer {
                    // Hosting is disabled on web: Play stays greyed.
                    button(ui, "Play", y, false);
                    y += 60.0;
                }
                if button(ui, "Play Offline", y, true) {
                    self.start_offline();
                }
                y += 60.0;
                if self.allow_multiplayer {
                    button(ui, "Connect", y, false);
                    y += 60.0;
                }
                if button(ui, "Config", y, true) {
                    self.screen = Screen::Config;
                }
            }
            Screen::Config => {
                let editable = self.allow_config_identity;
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
                    let r = egui::Rect::from_center_size(
                        egui::pos2(cx, y + 30.0),
                        egui::vec2(button_w, 38.0),
                    );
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
                        self.config.username = self.cfg_username.trim().to_string();
                        self.config.display_name = self.cfg_display.trim().to_string();
                        self.config.user_id =
                            self.cfg_user_id.trim().parse().unwrap_or(0);
                        save_config(&self.storage, &self.config);
                        rustudio_player::standalone::set_web_identity(self.identity());
                        self.notice = Some("Config saved.".into());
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
        self.loading_frames = self.loading_frames.saturating_add(1);
        let rect = ui.available_rect_before_wrap();
        let painter = ui.painter().clone();
        painter.rect_filled(rect, 0.0, egui::Color32::BLACK);
        let cx = rect.center().x;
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
            egui::Rect::from_min_max(
                egui::pos2(rect.left() + 40.0, bar_y),
                egui::pos2(rect.right() - 40.0, bar_y + 3.0),
            ),
            1.5,
            egui::Color32::from_gray(55),
        );
        let elapsed = self
            .loading_since
            .map(|since| since.elapsed().as_secs_f32())
            .unwrap_or(0.0);
        let t = (elapsed * 0.4) % 1.0;
        painter.rect_filled(
            egui::Rect::from_min_max(
                egui::pos2(rect.left() + 40.0, bar_y),
                egui::pos2(rect.left() + 40.0 + (rect.width() - 80.0) * t, bar_y + 3.0),
            ),
            1.5,
            egui::Color32::WHITE,
        );
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(16));
    }
}

fn config_identity(
    config: &Config,
    allow_config_identity: bool,
    default_identity: &(String, String, i64),
) -> (String, String, i64) {
    if allow_config_identity && !config.username.trim().is_empty() {
        let username = config.username.trim().to_string();
        let display = if config.display_name.trim().is_empty() {
            username.clone()
        } else {
            config.display_name.trim().to_string()
        };
        let user_id = if config.user_id != 0 {
            config.user_id
        } else {
            default_identity.2
        };
        (username, display, user_id)
    } else {
        default_identity.clone()
    }
}

fn save_config(storage: &IndexedDbStorage, config: &Config) {
    if let Ok(text) = serde_json::to_string_pretty(config) {
        storage.save(CONFIG_KEY, text.as_bytes());
    }
}

impl eframe::App for StandaloneWebApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        rustudio_core::sim_clock::advance();
        let ctx = ui.ctx().clone();
        if rustudio_engine::fallback::poll(&ctx) {
            rustudio_engine::ti::install(&ctx);
        }
        let now = Instant::now();
        let dt = now
            .duration_since(self.last_frame)
            .as_secs_f32()
            .clamp(0.001, 0.1);
        self.last_frame = now;
        self.game.frame_no += 1;
        self.game.poll_assets();
        self.game.tick_effects(&ctx);
        self.game.game_keys(&ctx, true);
        let shift = ctx.input(|i| i.modifiers.shift);
        match self.screen {
            Screen::Menu | Screen::Config => self.menu_frame(ui),
            Screen::InGame => {
                self.game_frame(&ctx, dt, shift);
                if self.screen != Screen::InGame {
                    self.menu_frame(ui);
                    return;
                }
                if self.loading.is_none() && rustudio_engine::play_teleport::in_flight() {
                    self.show_loading("Teleporting");
                }
                if self.loading.is_some() || rustudio_engine::play_teleport::in_flight() {
                    self.loading_overlay(ui);
                } else {
                    egui::CentralPanel::default()
                        .frame(egui::Frame::new().fill(egui::Color32::BLACK))
                        .show(ui, |ui| {
                            self.game.player_viewport(ui, Instant::now());
                        });
                }
            }
        }
        self.game.scene.sync(&mut self.game.doc);
        ctx.request_repaint_after(std::time::Duration::from_millis(8));
    }
}
