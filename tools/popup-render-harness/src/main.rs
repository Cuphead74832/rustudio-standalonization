//! Headless visual test for the Export Profiles popup.
//!
//! Draws the exact popup code from `src/standalone_ui.rs` (extracted
//! verbatim by `build.rs` between the POPUP-RENDER-HARNESS markers)
//! into an egui context at a given screen size, tessellates it, and
//! software-rasterizes the meshes (font atlas included) to a PNG.
//! No GPU/window needed.
//!
//! Only the popup's data types are mirrored here (`ProfileDraft`
//! fields, `TargetPlatform`, `file_dialog::Purpose`); every layout
//! decision in the screenshots comes from the shipped code. If the
//! popup starts using a field/method these mirrors lack, this crate
//! stops compiling, which is the reminder to update the mirrors.
//!
//! Usage: popup-render-harness <out-dir> [scenario]
//!   scenario: fresh (default) | persisted-huge | zoom125 | zoom150
//! `persisted-huge` first opens a same-titled 840x1250 window in the
//! same egui context, simulating an oversized window rect persisted
//! by an older layout, then opens the real popup.
//! Exit code is non-zero if the popup touches a screen edge.

use std::collections::HashMap;

// ---- mirrors of the popup's data types (see module docs) ----

pub mod file_dialog {
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum Purpose {
        ExportIcon,
        ExportTemplate,
        ExportOutputDir,
        ExportContentsDir,
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TargetPlatform {
    Windows,
    Linux,
    Mac,
    Android,
}

impl TargetPlatform {
    pub const ALL: [TargetPlatform; 4] = [
        TargetPlatform::Windows,
        TargetPlatform::Linux,
        TargetPlatform::Mac,
        TargetPlatform::Android,
    ];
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
            "android" | "apk" => Some(TargetPlatform::Android),
            _ => None,
        }
    }
    pub fn allows_server(self) -> bool {
        matches!(self, TargetPlatform::Windows | TargetPlatform::Linux)
    }
    pub fn forces_single_file(self) -> bool {
        matches!(self, TargetPlatform::Mac | TargetPlatform::Android)
    }
}

#[derive(Clone)]
pub struct ProfileDraft {
    pub name: String,
    pub game_name: String,
    pub creator: String,
    pub game_id: String,
    pub default_user_id: String,
    pub default_username: String,
    pub default_display_name: String,
    pub icon_path: String,
    pub platform: String,
    pub bundle_id: String,
    pub template: String,
    pub allow_multiplayer: bool,
    pub single_file: bool,
    pub embed_places: bool,
    pub bytecode_scripts: bool,
    pub obfuscate: bool,
    pub allow_config_identity: bool,
    pub debug_logs: bool,
    pub recrawl_on_export: bool,
    pub block_user_id_1: bool,
    pub sleep_places: bool,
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

impl ProfileDraft {
    fn platform(&self) -> TargetPlatform {
        TargetPlatform::from_label(&self.platform).unwrap_or(TargetPlatform::Windows)
    }
}

// The shipped popup code, extracted verbatim by build.rs.
include!(concat!(env!("OUT_DIR"), "/popup.rs"));

// ---- software rasterizer for egui's tessellated meshes ----

struct Canvas {
    w: u32,
    h: u32,
    px: Vec<[u8; 4]>, // premultiplied RGBA
}

impl Canvas {
    fn new(w: u32, h: u32, bg: [u8; 4]) -> Self {
        Self { w, h, px: vec![bg; (w * h) as usize] }
    }

    fn blend(&mut self, x: i32, y: i32, src: [f32; 4]) {
        if x < 0 || y < 0 || x >= self.w as i32 || y >= self.h as i32 {
            return;
        }
        let i = (y as u32 * self.w + x as u32) as usize;
        let dst = self.px[i];
        let inv = 1.0 - src[3];
        for c in 0..4 {
            self.px[i][c] = (src[c] * 255.0 + dst[c] as f32 * inv).round().clamp(0.0, 255.0) as u8;
        }
    }

    fn triangle(
        &mut self,
        v: [(f32, f32, f32, f32, [f32; 4]); 3], // x, y, u, v, premultiplied color 0..1
        clip: egui::Rect,
        tex: Option<&egui::ColorImage>,
    ) {
        let (x0, y0) = (v[0].0, v[0].1);
        let (x1, y1) = (v[1].0, v[1].1);
        let (x2, y2) = (v[2].0, v[2].1);
        let area = (x1 - x0) * (y2 - y0) - (x2 - x0) * (y1 - y0);
        if area.abs() < f32::EPSILON {
            return;
        }
        let min_x = x0.min(x1).min(x2).floor().max(clip.min.x.floor()) as i32;
        let max_x = x0.max(x1).max(x2).ceil().min(clip.max.x.ceil()) as i32;
        let min_y = y0.min(y1).min(y2).floor().max(clip.min.y.floor()) as i32;
        let max_y = y0.max(y1).max(y2).ceil().min(clip.max.y.ceil()) as i32;
        for y in min_y..max_y {
            for x in min_x..max_x {
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                let w0 = ((x1 - px) * (y2 - py) - (x2 - px) * (y1 - py)) / area;
                let w1 = ((x2 - px) * (y0 - py) - (x0 - px) * (y2 - py)) / area;
                let w2 = 1.0 - w0 - w1;
                if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
                    continue;
                }
                let u = w0 * v[0].2 + w1 * v[1].2 + w2 * v[2].2;
                let vv = w0 * v[0].3 + w1 * v[1].3 + w2 * v[2].3;
                let mut col = [0.0f32; 4];
                for c in 0..4 {
                    col[c] = w0 * v[0].4[c] + w1 * v[1].4[c] + w2 * v[2].4[c];
                }
                if let Some(tex) = tex {
                    let (tw, th) = (tex.size[0] as f32, tex.size[1] as f32);
                    let tx = (u * tw).floor().clamp(0.0, tw - 1.0) as usize;
                    let ty = (vv * th).floor().clamp(0.0, th - 1.0) as usize;
                    let t = tex.pixels[ty * tex.size[0] + tx];
                    let ta = [t.r(), t.g(), t.b(), t.a()];
                    for c in 0..4 {
                        col[c] *= ta[c] as f32 / 255.0;
                    }
                }
                self.blend(x, y, col);
            }
        }
    }
}

fn render(ctx: &egui::Context, mut output: egui::FullOutput, w: u32, h: u32, bg: [u8; 4]) -> Canvas {
    // Texture deltas must be applied before tessellation consumers
    // sample them; keep a persistent map across frames via a static.
    use std::sync::Mutex;
    static TEXTURES: Mutex<Option<HashMap<egui::TextureId, egui::ColorImage>>> = Mutex::new(None);
    let mut guard = TEXTURES.lock().unwrap();
    let textures = guard.get_or_insert_with(HashMap::new);
    for (id, deltas) in &output.textures_delta.set {
      for delta in deltas {
        match &delta.image {
            egui::ImageData::Color(img) => {
                if let Some([ox, oy]) = delta.pos {
                    if let Some(existing) = textures.get_mut(id)
                        .filter(|e| ox + img.size[0] <= e.size[0] && oy + img.size[1] <= e.size[1])
                    {
                        for y in 0..img.size[1] {
                            for x in 0..img.size[0] {
                                existing.pixels[(oy + y) * existing.size[0] + (ox + x)] =
                                    img.pixels[y * img.size[0] + x];
                            }
                        }
                        continue;
                    }
                }
                textures.insert(*id, (**img).clone());
            }
        }
      }
    }
    output.textures_delta.clear();
    let ppp = output.pixels_per_point;
    let primitives = ctx.tessellate(output.shapes, ppp);
    let mut canvas = Canvas::new(w, h, bg);
    for prim in &primitives {
        if let egui::epaint::Primitive::Mesh(mesh) = &prim.primitive {
            let clip = egui::Rect::from_min_max(
                prim.clip_rect.min * ppp,
                prim.clip_rect.max * ppp,
            );
            let tex = textures.get(&mesh.texture_id);
            for tri in mesh.indices.chunks_exact(3) {
                let mut v = [(0.0, 0.0, 0.0, 0.0, [0.0; 4]); 3];
                for (i, &idx) in tri.iter().enumerate() {
                    let vert = &mesh.vertices[idx as usize];
                    let c = vert.color;
                    v[i] = (
                        vert.pos.x * ppp,
                        vert.pos.y * ppp,
                        vert.uv.x,
                        vert.uv.y,
                        [
                            c.r() as f32 / 255.0,
                            c.g() as f32 / 255.0,
                            c.b() as f32 / 255.0,
                            c.a() as f32 / 255.0,
                        ],
                    );
                }
                canvas.triangle(v, clip, tex);
            }
        }
    }
    for id in &output.textures_delta.free {
        textures.remove(id);
    }
    canvas
}

// ---- scenario ----

fn realistic_profiles() -> Vec<ProfileDraft> {
    let mut win = ProfileDraft::default();
    win.game_name = "EXAMPLEGAME".into();
    win.creator = "ME".into();
    win.game_id = "123".into();
    win.default_user_id = "1".into();
    win.default_username = "YES".into();
    win.default_display_name = "NO".into();
    win.icon_path = r"C:\Users\Example\Pictures\Big_Wall.png".into();
    win.output_dir = r"C:\Users\Example\Documents\temp".into();
    let mut server = win.clone();
    server.name = "Server".into();
    server.template = "Server".into();
    let mut android = win.clone();
    android.name = "ANDROID".into();
    android.platform = "Android".into();
    android.single_file = true;
    vec![win, server, android]
}

fn run_scenario(out_dir: &str, scenario: &str, w: u32, h: u32) -> bool {
    let ctx = egui::Context::default();
    ctx.set_visuals(egui::Visuals::dark());
    let zoom = match scenario {
        "zoom125" => 1.25,
        "zoom150" => 1.5,
        _ => 1.0,
    };
    if zoom != 1.0 {
        ctx.set_zoom_factor(zoom);
    }
    let screen = egui::Rect::from_min_size(
        egui::Pos2::ZERO,
        egui::vec2(w as f32 / zoom, h as f32 / zoom),
    );
    let input = |time: f64| egui::RawInput {
        screen_rect: Some(screen),
        time: Some(time),
        ..Default::default()
    };

    if scenario == "persisted-huge" {
        // Simulate an oversized rect persisted by an older layout:
        // open a same-titled window at 840x1250 first.
        for frame in 0..3 {
            let _ = ctx.run_ui(input(frame as f64 / 60.0), |ui| {
                egui::Window::new("Export Profiles")
                    .collapsible(false)
                    .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                    .fixed_size([840.0, 1250.0])
                    .show(ui.ctx(), |ui| {
                        ui.label("old layout");
                    });
            });
        }
    }

    let mut profiles = realistic_profiles();
    let mut selected = 0usize;
    // Places 1/22/23/24 in the offline project.
    let offline = ExportProfilesOffline {
        root: r"C:\Users\Example\Documents\temp\Testproject2".into(),
        places: 4,
    };
    let bg = [45u8, 55, 70, 255];
    let mut canvas = Canvas::new(w, h, bg);
    for frame in 0..6 {
        let output = ctx.run_ui(input(1.0 + frame as f64 / 60.0), |ui| {
            let _ = show_export_profiles_window(
                ui.ctx(),
                &mut profiles,
                &mut selected,
                Some(&offline),
                None,
                false,
                false,
            );
        });
        canvas = render(&ctx, output, w, h, bg);
    }

    // Bounding box of everything that is not background.
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (w, h, 0u32, 0u32);
    for y in 0..h {
        for x in 0..w {
            // Ignore the faint drop shadow: measure the window
            // frame itself, which is what must stay on screen.
            let px = canvas.px[(y * w + x) as usize];
            if (0..3).any(|c| (px[c] as i32 - bg[c] as i32).abs() > 14) {
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
    }
    let path = format!("{out_dir}/round11-popup-{w}x{h}.png");
    let mut img = image::RgbaImage::new(w, h);
    for y in 0..h {
        for x in 0..w {
            img.put_pixel(x, y, image::Rgba(canvas.px[(y * w + x) as usize]));
        }
    }
    img.save(&path).expect("save png");
    let margins = (min_x, min_y, w - 1 - max_x, h - 1 - max_y);
    println!(
        "{scenario} {w}x{h}: popup bbox x {min_x}..={max_x} y {min_y}..={max_y} \
         ({}x{}), margins L{} T{} R{} B{} -> {path}",
        max_x + 1 - min_x,
        max_y + 1 - min_y,
        margins.0,
        margins.1,
        margins.2,
        margins.3,
    );
    margins.0 >= 8 && margins.1 >= 8 && margins.2 >= 8 && margins.3 >= 8
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let out_dir = args.get(1).map(|s| s.as_str()).unwrap_or(".");
    let scenario = args.get(2).map(|s| s.as_str()).unwrap_or("fresh");
    std::fs::create_dir_all(out_dir).expect("create out dir");
    let mut ok = true;
    for (w, h) in [(1920, 1080), (1280, 720), (800, 600)] {
        ok &= run_scenario(out_dir, scenario, w, h);
    }
    if !ok {
        eprintln!("FAIL: popup touches a screen edge");
        std::process::exit(1);
    }
    println!("OK: popup fits with margins at all sizes ({scenario})");
}

#[cfg(test)]
mod tests {
    use super::{export_profiles_fields_height, export_profiles_size};

    /// Same assertions as the root crate's
    /// `export_profiles_window_fits_screen_without_blank_sea` test,
    /// run against the extracted popup code so the layout math is
    /// executed without linking the whole studio.
    #[test]
    fn export_profiles_window_fits_screen_without_blank_sea() {
        for (w, h) in [(1920.0, 1080.0), (1280.0, 720.0), (800.0, 600.0), (640.0, 480.0)] {
            let size = export_profiles_size(w, h);
            assert!(size[0] <= w - 40.0, "width must fit {w}x{h}: {size:?}");
            assert!(size[1] <= h - 40.0, "height must fit {w}x{h}: {size:?}");
            assert!(size[1] <= 646.0, "height {size:?} for {w}x{h}");
            let fields = export_profiles_fields_height(size[1], 0.0, 0.0);
            assert!(fields + 386.0 <= size[1] + 0.5, "{w}x{h} fields {fields}");
            assert!(fields >= 40.0, "{w}x{h} fields {fields}");
        }
        assert_eq!(export_profiles_size(1920.0, 1080.0), [840.0, 646.0]);
        assert_eq!(export_profiles_fields_height(646.0, 0.0, 0.0), 260.0);
        assert_eq!(export_profiles_size(800.0, 600.0), [760.0, 560.0]);
        assert_eq!(export_profiles_fields_height(560.0, 15.0, 0.0), 159.0);
        assert_eq!(export_profiles_fields_height(560.0, 15.0, 52.0), 107.0);
    }
}
