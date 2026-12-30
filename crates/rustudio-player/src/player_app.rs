//! The game window and headless entry point.

use std::{path::PathBuf, time::Instant};

use rustudio_core::{doc::Document, log::LogLine};
use rustudio_engine::{runtime::RunMode, theme};

use crate::{
    game::{build_demo_parts, Game, GameHost},
    offscreen,
    run_harness::{HarnessAction, HarnessInput, RunHarness, EXIT_CODE},
};

#[derive(Default)]
struct PlayerHost {
    end_value: Option<String>,
}

impl GameHost for PlayerHost {
    fn end_test(&mut self, value: String, _: &[LogLine]) {
        self.end_value = Some(value);
    }
}

use crate::play::network::Network;

struct PlayerApp {
    network: Option<Network>,
    game: Game,
    host: PlayerHost,
    run: RunHarness,
    /// Explicit multi-client count (`--play-multi N`, 0..=8) if passed; when
    /// `None`, falls back to `rustudio_settings::clients()` (`--clients N` /
    /// `RUSTUDIO_CLIENTS`) and uses multi-client Play when > 1.
    multi_clients: Option<usize>,
    last_frame: Instant,
    last_work_ms: f32,
    applied_theme_rev: u64,
    /// Ctrl+F6: the profiler over the lower part of the window.
    profiler: Option<rustudio_profiler_ui::ProfilerWindow>,
    /// Standalone (exported game) runtime, when the exe carries a payload.
    standalone: Option<Box<crate::standalone::StandaloneApp>>,
}

impl PlayerApp {
    fn new(
        ctx: &egui::Context,
        rs: Option<egui_wgpu::RenderState>,
        wayland: Option<bool>,
        open: Option<PathBuf>,
        run: RunHarness,
        demo: bool,
        multi_clients: Option<usize>,
        network: Option<Network>,
        standalone: Option<Box<crate::standalone::StandaloneApp>>,
    ) -> Self {
        rustudio_engine::ti::install(ctx);
        theme::apply(ctx);
        // Ctrl+Q is the game's, not a quit: egui closes the window on
        // Command+Q by default, which is Ctrl+Q off macOS, and a game bound
        // to Ctrl or Q lost the session. Roblox's Windows client doesn't quit
        // on it; a Mac app does on Cmd+Q, so macOS keeps it.
        if !cfg!(target_os = "macos") {
            ctx.options_mut(|o| o.quit_shortcuts.clear());
        }
        rustudio_engine::mouse_lock::note_window(wayland);
        let mut game = Game::new(rs);
        game.info(format!(
            "rustudio {} ready. Reflection database has {} classes.",
            env!("CARGO_PKG_VERSION"),
            rustudio_core::doc::db().classes.len()
        ));
        // A standalone never reads the shared studio crash
        // directory (its own reports, when Debug logs are on, go to
        // standalone.log beside the exe).
        if standalone.is_none() {
            for line in rustudio_core::crash::unseen_reports() {
                game.error(line);
            }
        }
        if game.renderer.is_none() && !run.no_render {
            game.error("No wgpu renderer available; the 3D viewport is disabled.");
        }
        if let Some(path) = open {
            match Document::open(&path) {
                Ok(doc) => {
                    let n = doc.dom.descendants().count();
                    game.doc = doc;
                    if !game.use_saved_camera() {
                        game.frame_all();
                    }
                    game.info(format!("Opened {} ({n} instances)", path.display()));
                }
                Err(e) => game.error(format!("Could not open {}: {e}", path.display())),
            }
        } else if demo {
            build_demo_parts(&mut game.doc);
            game.frame_all();
        }
        if let Some([x, y, z, yaw, pitch]) = run.camera {
            game.cam.pos = glam::Vec3::new(x, y, z);
            game.cam.yaw = yaw.to_radians();
            game.cam.pitch = pitch.to_radians();
            game.cam.focus = game.cam.pos + game.cam.forward() * 50.0;
        }
        game.fixed_dt = rustudio_core::sim_clock::dt().or_else(|| {
            std::env::var("RUSTUDIO_FIXED_DT").ok()?.parse::<f32>().ok()
                .filter(|hz| *hz > 0.0).map(|hz| 1.0 / hz)
        });
        if standalone.is_none() && network.is_none() && (run.bench.is_none() || std::env::var_os("RUSTUDIO_SESSION").is_some())
            && std::env::var_os("RUSTUDIO_NO_SESSION").is_none()
        {
            game.account.restore();
        }
        // An exported standalone writes nothing to the rustudio appdata:
        // game settings stay in memory for the run.
        game.keep_game_settings = standalone.is_none()
            && run.bench.is_none() && run.screenshot.is_none()
            && run.input.actions.is_empty() && run.shots.is_empty()
            && std::env::var_os("RUSTUDIO_NO_LAYOUT").is_none();
        game.show_core_gui = run.show_core_gui;
        game.allow_multi_window = false;
        Self { game, host: PlayerHost::default(), run, multi_clients, network, last_frame: Instant::now(), last_work_ms: 0.0, applied_theme_rev: theme::rev(), profiler: None, standalone }
    }

    /// Standalone frame: menu or session, no studio panels, no profiler.
    /// Leaving a game returns to the menu (standalone.rs). The harness
    /// options a scripted run passes (--seconds/--screenshot/--log/
    /// --result, timed clicks/keys) are honoured so an exported client
    /// can be driven and checked headlessly; a plain launch passes none
    /// and never finishes a "run".
    fn frame_standalone(&mut self, ui: &mut egui::Ui) {
        #[cfg(target_os = "android")]
        {
            static FIRST_FRAME: std::sync::atomic::AtomicBool =
                std::sync::atomic::AtomicBool::new(false);
            if !FIRST_FRAME.swap(true, std::sync::atomic::Ordering::Relaxed) {
                ::log::info!(
                    target: "rustudio::android",
                    "phase: standalone first frame (menu/session shell)"
                );
            }
        }
        rustudio_core::sim_clock::advance();
        let ctx = ui.ctx().clone();
        if rustudio_engine::fallback::poll(&ctx) {
            rustudio_engine::ti::install(&ctx);
        }
        let frame_start = Instant::now();
        let dt = frame_start.duration_since(self.last_frame).as_secs_f32().clamp(0.001, 0.1);
        self.last_frame = frame_start;
        self.game.frame_no += 1;
        self.game.poll_assets();
        self.game.tick_effects(&ctx);
        self.game.game_keys(&ctx, true);
        let shift = self.run.input.shift;
        let mut standalone = self.standalone.take().expect("standalone");
        standalone.frame(&mut self.game, &mut self.host, ui, dt, shift);
        self.standalone = Some(standalone);
        // The microphone indicator/button over the game, as in the player
        // frame. No consent question in a standalone (microphone.rs
        // permission is allowed there and nothing is persisted).
        self.game.show_microphone(&ctx);
        self.game.scene.sync(&mut self.game.doc);
        rustudio_engine::runtime::domains::assets_cloud::capture::frame_tick(&ctx, self.game.viewport_rect);
        self.run.end_value = self.host.end_value.take().or(self.run.end_value.take());
        if self.game.is_playing() {
            self.run.play_started.get_or_insert_with(rustudio_core::sim_clock::now);
        }
        if self.run.end_after.is_some()
            || self.run.screenshot.is_some()
            || self.run.result.is_some()
            || self.run.end_value.is_some()
        {
            let reason = self
                .run
                .tick_before_shot(&mut self.game, self.last_work_ms)
                .or_else(|| self.run.tick_shots(&self.game, &ctx, |_, _, _| {}));
            if let Some(reason) = reason {
                self.run.finish_run(&self.game, &ctx, reason, []);
            }
        }
        self.last_work_ms = frame_start.elapsed().as_secs_f32() * 1000.0;
        // Pace standalone repaints: an unconditional request_repaint
        // spins as fast as the GPU allows wherever vsync does not cap
        // it (menu/loading screens especially), ramping fans and
        // starving network ticks. ~120 fps ceiling; vsync still caps
        // lower-refresh displays.
        let work = frame_start.elapsed();
        let target = std::time::Duration::from_micros(8_333);
        if work >= target {
            ctx.request_repaint();
        } else {
            ctx.request_repaint_after(target - work);
        }
    }

    fn frame(&mut self, ui: &mut egui::Ui) {
        if self.standalone.is_some() {
            self.frame_standalone(ui);
            return;
        }
        rustudio_core::profiler::frame(rustudio_core::profiler::FrameKind::Render);
        let _frame_scope = rustudio_core::bench::scope("frame");
        rustudio_core::sim_clock::advance();
        if std::env::var_os("RUSTUDIO_GAME_CLOCK").is_none() {
            if let Some(sim_dt) = rustudio_core::sim_clock::dt_f64() {
                rustudio_engine::runtime::advance_sim_clock_frame(sim_dt);
            }
        }
        let ctx = ui.ctx().clone();
        if rustudio_engine::fallback::poll(&ctx) {
            rustudio_engine::ti::install(&ctx);
        }
        let cur_theme_rev = theme::rev();
        if cur_theme_rev != self.applied_theme_rev {
            theme::apply(&ctx);
            self.applied_theme_rev = cur_theme_rev;
        }
        let frame_start = Instant::now();
        let dt = frame_start.duration_since(self.last_frame).as_secs_f32();
        self.last_frame = frame_start;
        let game = &mut self.game;
        game.frame_no += 1;
        rustudio_core::load_trace::frame(game.frame_no - 1, dt as f64 * 1000.0);
        game.poll_assets();
        game.tick_effects(&ctx);
        game.game_keys(&ctx, true);
        if let Some(net) = &mut self.network {
            let step = game.play_step(dt);
            if let Err(e) = net.tick(game, &mut self.host, &ctx, step, self.run.input.shift) {
                game.error(format!("Network Play ended: {e}"));
                self.run.finish_run(game, &ctx, "disconnect", []);
                return;
            }
            if game.is_playing() {
                self.run.start_play = false;
                self.run.play_started.get_or_insert_with(rustudio_core::sim_clock::now);
                if game.fixed_dt.is_some() {
                    self.run.advance_play_game_time(step, game.fixed_dt);
                }
            }
        } else if game.is_playing() {
            let step = game.play_step(dt);
            if game.fixed_dt.is_some() {
                self.run.advance_play_game_time(step, game.fixed_dt);
            }
            game.pre_capture_focused_client_input(&ctx);
            let _scope = rustudio_core::bench::scope("play_tick");
            game.play_tick(&ctx, step, &mut self.host, true, self.run.input.shift);
            if rustudio_core::motion_trace::on() {
                if let (Some(s), Some(p)) = (game.play.as_ref(), rustudio_core::motion_trace::own_root(&game.doc)) {
                    let c = game.cam.pos;
                    rustudio_core::motion_trace::record('D', format_args!(
                        "{dt:.6} {:.6} {:.4} {:.4} {:.4} {:.4} {:.4} {:.4}", s.time, p.x, p.y, p.z, c.x, c.y, c.z
                    ));
                }
            }
            // A play-testing teleport: this session ends, the destination's begins.
            if game.poll_teleport() {
                game.stop_play(&mut self.host);
                if game.use_gameplay_worker() {
                    game.start_play_threaded(RunMode::Play, &mut self.host, false, None);
                } else {
                    game.start_play(RunMode::Play, &mut self.host, false, None);
                }
            }
        }
        self.run.end_value = self.host.end_value.take().or(self.run.end_value.take());
        if game.is_playing() {
            game.drain_play_clients_for_render(None);
        }
        game.scene.sync(&mut game.doc);
        egui::CentralPanel::default().frame(egui::Frame::new().fill(theme::bg())).show(ui, |ui| {
            let _scope = rustudio_core::bench::scope("viewport");
            game.player_viewport(ui, self.run.started);
        });
        // Ctrl+F6 (Studio's MicroProfiler key in a game): the profiler overlay;
        // RUSTUDIO_PROFILER_OVERLAY=1 opens it from the start (checks).
        if let Some(on) = rustudio_engine::gui::share().microprofiler_req.take() {
            self.profiler = if on {
                Some(self.profiler.take().unwrap_or_else(rustudio_profiler_ui::ProfilerWindow::new))
            } else {
                None
            };
        }
        let toggle = ctx.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, egui::Key::F6))
            || (self.profiler.is_none() && game.frame_no == 2 && std::env::var_os("RUSTUDIO_PROFILER_OVERLAY").is_some());
        if toggle {
            self.profiler = match self.profiler.take() {
                Some(_) => None,
                None => Some(rustudio_profiler_ui::ProfilerWindow::new()),
            };
        }
        if let Some(p) = self.profiler.as_mut() {
            let screen = ctx.content_rect();
            let rect = egui::Rect::from_min_max(
                egui::pos2(screen.left() + 12.0, screen.top() + screen.height() * 0.34),
                egui::pos2(screen.right() - 12.0, screen.bottom() - 12.0),
            );
            egui::Area::new(egui::Id::new("profiler-overlay"))
                .order(egui::Order::Foreground)
                .fixed_pos(rect.min)
                .fade_in(false)
                .show(&ctx, |ui| {
                    ui.set_min_size(rect.size());
                    ui.set_max_size(rect.size());
                    let mut c = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                    c.set_clip_rect(rect);
                    p.show(&mut c);
                    ui.allocate_rect(rect, egui::Sense::click_and_drag());
                });
        }
        game.show_microphone(&ctx);
        rustudio_engine::runtime::domains::assets_cloud::capture::frame_tick(&ctx, game.viewport_rect);
        if self.network.is_none() && self.run.start_play && game.viewport_rect.is_positive() && game.frame_no >= 2 {
            self.run.start_play = false;
            let multi = self.multi_clients.or_else(|| {
                let n = rustudio_core::rustudio_settings::clients();
                (n > 1).then_some(n)
            });
            if let Some(n) = multi {
                if game.use_gameplay_worker() {
                    game.start_play_multi_threaded(n, &mut self.host, false, None);
                } else {
                    game.start_play_multi(n, &mut self.host, false, None);
                }
            } else if game.use_gameplay_worker() {
                game.start_play_threaded(RunMode::Play, &mut self.host, false, None);
            } else {
                game.start_play(RunMode::Play, &mut self.host, false, None);
            }
            self.run.play_started = Some(rustudio_core::sim_clock::now());
        }
        let reason = self.run.tick_before_shot(game, self.last_work_ms)
            .or_else(|| self.run.tick_shots(game, &ctx, |_, _, _| {}));
        self.last_work_ms = frame_start.elapsed().as_secs_f32() * 1000.0;
        crate::profiler_counters::sample(game);
        if let Some(rs) = game.render_state.as_ref().filter(|_| rustudio_render::gpu_timing::on()) {
            // (after the frame's submits, which may still be on the render
            // thread; a job only while GPU spans are timed)
            let (device, queue) = (rs.device.clone(), rs.queue.clone());
            rustudio_render::render_thread::run(move || rustudio_render::gpu_timing::end_frame(&device, &queue));
        }
        let bench_done = self.run.bench_frame(game, &ctx, self.last_work_ms, dt);
        if let Some(reason) = reason.or(bench_done.then_some("bench")) {
            self.run.finish_run(game, &ctx, reason, []);
        } else if !game.is_playing() && !self.run.start_play
            && self.run.end_after.is_none() && self.run.screenshot.is_none()
            && self.run.bench.is_none()
        {
            self.run.finish_run(game, &ctx, "leave", []);
        }
        // RunService:setThrottleFramerateEnabled(true): the next frame waits.
        if rustudio_engine::runtime::THROTTLE_FRAMERATE.load(std::sync::atomic::Ordering::Relaxed) {
            ctx.request_repaint_after(std::time::Duration::from_secs_f32(1.0 / rustudio_core::mech::APP_THROTTLE_FPS));
        } else {
            ctx.request_repaint();
        }
    }
}

impl eframe::App for PlayerApp {
    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        rustudio_render::gpu_health::check();
        rustudio_render::pipeline_cache::save(false);
        self.frame(ui);
    }

    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        let now = self.run.now();
        self.run.input.inject(self.game.viewport_rect, self.game.device.as_ref().map_or(1.0, |v| v.k), self.game.lock_center_held(), now, raw, |_, _| {});
        if self.game.play_game_input() && ctx.memory(|m| m.focused().is_none()) {
            crate::keys::PhysicalKeys::keep_tab_for_game(raw);
        }
        self.game.phys.ingest(raw);
    }

    fn on_exit(&mut self) {
        // Closing the window mid-game closes the session gracefully
        // (BindToClose runs) so a final DataStore save persists,
        // instead of dropping the session where it stood.
        if let Some(mut standalone) = self.standalone.take() {
            standalone.on_exit(&mut self.game, &mut self.host);
            self.standalone = Some(standalone);
        }
        rustudio_render::pipeline_cache::save(true);
        rustudio_core::telemetry::flush();
    }
}

/// Windows: give a Server standalone a console when it has none (a
/// GUI-subsystem exe has no std handles: logs vanish, stdin `quit`
/// can never be typed, and the server looks like a background task).
/// New exports are patched to the CUI subsystem at export time and
/// already have a console or a redirection; those are left exactly
/// as launched (`server.exe > log.txt` keeps its redirect). Only a
/// process with no usable stdout attaches to its parent's console
/// (launched from a terminal) or allocates a fresh one (Explorer),
/// then points stdin/stdout/stderr at it. No-op off Windows.
#[cfg(windows)]
fn ensure_server_console(title: &str) {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    type Handle = *mut core::ffi::c_void;
    const STD_INPUT_HANDLE: u32 = -10i32 as u32;
    const STD_OUTPUT_HANDLE: u32 = -11i32 as u32;
    const STD_ERROR_HANDLE: u32 = -12i32 as u32;
    const ATTACH_PARENT_PROCESS: u32 = -1i32 as u32;
    const GENERIC_READ: u32 = 0x8000_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const FILE_SHARE_READ: u32 = 1;
    const FILE_SHARE_WRITE: u32 = 2;
    const OPEN_EXISTING: u32 = 3;
    extern "system" {
        fn GetStdHandle(which: u32) -> Handle;
        fn GetConsoleMode(handle: Handle, mode: *mut u32) -> i32;
        fn AttachConsole(process_id: u32) -> i32;
        fn AllocConsole() -> i32;
        fn SetStdHandle(which: u32, handle: Handle) -> i32;
        fn SetConsoleTitleW(title: *const u16) -> i32;
        fn CreateFileW(
            name: *const u16,
            access: u32,
            share: u32,
            security: *mut core::ffi::c_void,
            creation: u32,
            flags: u32,
            template: Handle,
        ) -> Handle;
    }
    fn wide(text: &str) -> Vec<u16> {
        OsStr::new(text).encode_wide().chain([0]).collect()
    }
    // SAFETY: plain Win32 console calls; handles are checked before use
    // and intentionally leaked (they must live as long as the process).
    unsafe {
        let stdout = GetStdHandle(STD_OUTPUT_HANDLE);
        let mut mode = 0u32;
        let has_console = !stdout.is_null()
            && stdout as isize != -1
            && GetConsoleMode(stdout, &mut mode) != 0;
        // A redirected stdout (file/pipe) is not a console but is a
        // deliberate launch choice: keep it, and its stdin with it.
        let redirected = !stdout.is_null() && stdout as isize != -1 && !has_console;
        if has_console || redirected {
            return;
        }
        if AttachConsole(ATTACH_PARENT_PROCESS) == 0 && AllocConsole() == 0 {
            return;
        }
        let conin = wide("CONIN$");
        let conout = wide("CONOUT$");
        let input = CreateFileW(
            conin.as_ptr(),
            GENERIC_READ,
            FILE_SHARE_READ,
            core::ptr::null_mut(),
            OPEN_EXISTING,
            0,
            core::ptr::null_mut(),
        );
        let output = CreateFileW(
            conout.as_ptr(),
            GENERIC_WRITE,
            FILE_SHARE_WRITE,
            core::ptr::null_mut(),
            OPEN_EXISTING,
            0,
            core::ptr::null_mut(),
        );
        if !input.is_null() && input as isize != -1 {
            SetStdHandle(STD_INPUT_HANDLE, input);
        }
        if !output.is_null() && output as isize != -1 {
            SetStdHandle(STD_OUTPUT_HANDLE, output);
            SetStdHandle(STD_ERROR_HANDLE, output);
        }
        let title = wide(&format!("{title} server"));
        SetConsoleTitleW(title.as_ptr());
    }
}

#[cfg(not(windows))]
fn ensure_server_console(_title: &str) {}

/// Android standalone entry: an exported APK's payload was detected
/// from its assets (see `standalone::detect_android`); run the same
/// standalone shell (menu / session / teleport) the desktop player
/// runs, with the NativeActivity handed to winit. No studio panels,
/// no profiler, no harness.
#[cfg(target_os = "android")]
pub fn run_standalone_android(
    android_app: android_activity::AndroidApp,
    standalone: crate::standalone::StandaloneApp,
) -> eframe::Result<()> {
    rustudio_core::load_trace::init();
    standalone.install_crash_handler();
    let _ = rustudio_engine::runtime::process_start();
    rustudio_engine::runtime::luau_flags();
    rustudio_render::matpack::init_from_env();
    rustudio_core::rustudio_settings::init(false);
    rustudio_core::profiler::load_saved_config();
    let mut wgpu_options = offscreen::wgpu_options(false);
    wgpu_options.surface.present_mode = eframe::egui_wgpu::wgpu::PresentMode::AutoVsync;
    let title = standalone.window_title();
    let standalone = Some(Box::new(standalone));
    let run = RunHarness {
        shot_after: None,
        log_out: None,
        input: crate::run_harness::HarnessInput::default(),
        started: rustudio_core::sim_clock::now(),
        screenshot: None,
        screenshot_requested: false,
        start_play: false,
        camera: None,
        shots: Vec::new(),
        shot_next: 0,
        shot_lines: Vec::new(),
        from_play: false,
        play_started: None,
        playtest_only: false,
        playtest_seen: false,
        play_game_time: None,
        frame_ms: Vec::new(),
        last_frame: None,
        no_ui: true,
        no_render: false,
        show_core_gui: true,
        show_core_gui_explicit: false,
        end_after: None,
        fail_on_error: false,
        result: None,
        end_value: None,
        run_frames: Vec::new(),
        run_last: None,
        run_playing: false,
        finished: false,
        bench: None,
        profile: None,
        held: 0.0,
    };
    let options = eframe::NativeOptions {
        renderer: eframe::Renderer::Wgpu,
        viewport: egui::ViewportBuilder::default(),
        wgpu_options,
        event_loop_builder: Some(Box::new(move |b| {
            use winit::platform::android::EventLoopBuilderExtAndroid;
            b.with_android_app(android_app);
        })),
        ..Default::default()
    };
    ::log::info!(target: "rustudio::android", "phase: standalone run_native (event loop) starting");
    let result = eframe::run_native(&title, options, Box::new(move |cc| {
        ::log::info!(
            target: "rustudio::android",
            "phase: standalone app created (renderer={})",
            cc.wgpu_render_state.is_some()
        );
        Ok(Box::new(PlayerApp::new(
            &cc.egui_ctx,
            cc.wgpu_render_state.clone(),
            None,
            None,
            run,
            false,
            None,
            None,
            standalone,
        )))
    }));
    match &result {
        Ok(()) => ::log::info!(target: "rustudio::android", "phase: standalone event loop exited cleanly"),
        Err(e) => ::log::error!(target: "rustudio::android", "phase: standalone event loop failed: {e}"),
    }
    drain_render_thread();
    result
}

pub fn run() -> eframe::Result<()> {
    let argv: Vec<String> = std::env::args().collect();
    let mut open: Option<PathBuf> = None;
    let mut network_addr = None;
    let mut invite = None;
    fn invalid(reason: &str) -> ! {
        eprintln!("Network Play: {reason}");
        std::process::exit(2);
    }
    let mut demo = false;
    let mut screenshot: Option<PathBuf> = None;
    let mut bench: Option<PathBuf> = None;
    let mut profile_capture: Option<PathBuf> = None;
    let mut profile_instr = false;
    let mut seconds = rustudio_core::mech::PERF_SECONDS;
    let mut seconds_given = false;
    let mut shot_after = None;
    let mut shots = Vec::new();
    let mut from_play = false;
    let mut log_out = None;
    let mut actions = Vec::new();
    let mut camera = None;
    let mut fixed_dt = None;
    let mut fail_on_error = false;
    let mut result = None;
    let mut headless = false;
    let mut no_render = false;
    let mut device_scale: Option<f32> = None;
    let mut show_core_ui: Option<bool> = None;
    let mut multi_clients: Option<usize> = None;
    let mut standalone_payload: Option<PathBuf> = None;
    let mut standalone_port: Option<u16> = None;
    let mut debug_logs = false;
    let mut args = argv.iter().skip(1).cloned();
    while let Some(a) = args.next() {
        match a.as_str() {
            "--play-host" | "--play-connect" => {
                if network_addr.is_some() { invalid("specify exactly one host or connect address"); }
                let addr = args.next().and_then(|v| v.parse::<std::net::SocketAddr>().ok())
                    .unwrap_or_else(|| invalid("expected an IP address and port"));
                network_addr = Some((a == "--play-host", addr));
            }
            "--play-invite" => invite = Some(PathBuf::from(args.next().unwrap_or_else(|| invalid("missing invite path")))),
            "--standalone-payload" => {
                standalone_payload = Some(PathBuf::from(args.next().unwrap_or_else(|| invalid("missing payload path"))))
            }
            "--debug-logs" => debug_logs = true,
            "--port" => {
                standalone_port = Some(
                    args.next()
                        .and_then(|v| v.parse::<u16>().ok())
                        .unwrap_or_else(|| invalid("--port expects a port number")),
                )
            }
            "--screenshot" => screenshot = args.next().map(PathBuf::from),
            "--bench" => bench = args.next().map(PathBuf::from),
            "--profile-capture" => profile_capture = args.next().map(PathBuf::from),
            "--instr" => profile_instr = true,
            "--camera" => {
                let v: Vec<f32> = args
                    .next()
                    .unwrap_or_default()
                    .split(',')
                    .filter_map(|x| x.trim().parse().ok())
                    .collect();
                if v.len() == 5 {
                    camera = Some([v[0], v[1], v[2], v[3], v[4]]);
                }
            }
            "--shot-after" => shot_after = args.next().and_then(|s| s.parse().ok()),
            "--shots" => {
                shots = args
                    .next()
                    .map(|v| v.split(',').filter_map(|t| t.trim().parse().ok()).collect())
                    .unwrap_or_default()
            }
            "--from-play" => from_play = true,
            "--log" => log_out = args.next().map(PathBuf::from),
            "--click" | "--key" => {
                let v = args.next().unwrap_or_default();
                match HarnessAction::parse(&v, a == "--click") {
                    Some(x) => actions.extend(x),
                    None => eprintln!("{a}: can't read {v:?}"),
                }
            }
            "--dblclick" => {
                let v = args.next().unwrap_or_default();
                match HarnessAction::parse_dblclick(&v) {
                    Some(x) => actions.extend(x),
                    None => eprintln!("--dblclick: can't read {v:?} (X,Y@SECONDS)"),
                }
            }
            "--paste" => {
                let v = args.next().unwrap_or_default();
                match HarnessAction::parse_paste(&v) {
                    Some(x) => actions.push(x),
                    None => eprintln!("--paste: can't read {v:?} (TEXT@SECONDS)"),
                }
            }
            "--move" => {
                // The pointer to view position X,Y at S (hover, no buttons).
                let v = args.next().unwrap_or_default();
                match v.split_once('@').and_then(|(xy, at)| {
                    let (x, y) = xy.split_once(',')?;
                    Some((
                        at.trim().parse::<f32>().ok()?,
                        HarnessAction::PointerAt(x.trim().parse().ok()?, y.trim().parse().ok()?),
                    ))
                }) {
                    Some(x) => actions.push(x),
                    None => eprintln!("--move: can't read {v:?} (X,Y@SECONDS)"),
                }
            }
            "--wheel" => {
                let v = args.next().unwrap_or_default();
                match HarnessAction::parse_wheel(&v) {
                    Some(x) => actions.push(x),
                    None => eprintln!("--wheel: can't read {v:?} (NOTCHES@SECONDS or NOTCHES@SECONDS:X,Y)"),
                }
            }
            "--type" => {
                let v = args.next().unwrap_or_default();
                match HarnessAction::parse_type(&v) {
                    Some(x) => actions.push(x),
                    None => eprintln!("--type: can't read {v:?} (TEXT@SECONDS)"),
                }
            }
            "--shift" => {
                let v = args.next().unwrap_or_default();
                match v.split_once(':').and_then(|(a, h)| {
                    Some((a.trim().parse::<f32>().ok()?, h.trim().parse::<f32>().ok()?))
                }) {
                    Some((at, hold)) => {
                        actions.push((at, HarnessAction::Shift(true)));
                        actions.push((at + hold, HarnessAction::Shift(false)));
                    }
                    None => eprintln!("--shift: can't read {v:?} (SECONDS:HOLD)"),
                }
            }
            "--ldrag" => {
                let v = args.next().unwrap_or_default();
                match HarnessAction::parse_ldrag(&v) {
                    Some(list) => actions.extend(list),
                    None => eprintln!("--ldrag: can't read {v:?} (X1,Y1>X2,Y2@SECONDS)"),
                }
            }
            "--lhold" => {
                let v = args.next().unwrap_or_default();
                match HarnessAction::parse_lhold(&v) {
                    Some(list) => actions.extend(list),
                    None => eprintln!("--lhold: can't read {v:?} (X,Y@SECONDS:HOLD)"),
                }
            }
            "--rhold" => {
                let v = args.next().unwrap_or_default();
                match HarnessAction::parse_rhold(&v) {
                    Some(x) => actions.extend(x),
                    None => eprintln!("--rhold: can't read {v:?} (SECONDS:HOLD)"),
                }
            }
            "--rdrag" => {
                let v = args.next().unwrap_or_default();
                match HarnessAction::parse_rdrag(&v) {
                    Some(x) => actions.extend(x),
                    None => eprintln!("--rdrag: can't read {v:?} (DX,DY@SECONDS[:X,Y])"),
                }
            }
            "--clients" => {
                let v = args.next().unwrap_or_default();
                match v.parse::<usize>() {
                    Ok(n) if n >= 1 => rustudio_core::rustudio_settings::set_clients(n),
                    _ => {
                        eprintln!("--clients: expected integer >= 1, got {v:?}");
                        std::process::exit(2);
                    }
                }
            }
            "--play-multi" => {
                let n: usize = args
                    .next()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or_else(|| {
                        eprintln!("--play-multi requires a client count (0..=8)");
                        std::process::exit(2);
                    });
                multi_clients = Some(n.min(8));
            }
            "--luau" => {
                // --luau server|client[:N] FILE@S
                let side = args.next().unwrap_or_default();
                let v = args.next().unwrap_or_default();
                match v.rsplit_once('@').and_then(|(f, at)| {
                    Some((std::fs::read_to_string(f).ok()?, at.parse::<f32>().ok()?))
                }) {
                    Some((code, at)) => match HarnessAction::parse_luau(&side, code) {
                        Ok(act) => actions.push((at, act)),
                        Err(e) => {
                            eprintln!("{e}");
                            std::process::exit(2);
                        }
                    },
                    None => eprintln!("--luau: can't read {v:?} (FILE@SECONDS)"),
                }
            }
            "--window" => {
                args.next();
            }
            "--seconds" => {
                seconds = args.next().and_then(|s| s.parse().ok()).unwrap_or(seconds);
                seconds_given = true;
            }
            "--fail-on-error" => fail_on_error = true,
            "--fixed-dt" => {
                let v = args.next().unwrap_or_default();
                match rustudio_core::sim_clock::parse_dt(&v) {
                    Some(dt) => fixed_dt = Some(dt),
                    None => {
                        eprintln!("--fixed-dt: can't read {v:?} (1/60, 0.0166 or 60hz)");
                        std::process::exit(2);
                    }
                }
            }
            "--rtt" => {
                let v = args.next().unwrap_or_default();
                match v.parse::<f64>() {
                    Ok(ms) if ms.is_finite() && ms >= 0.0 => {
                        rustudio_core::rustudio_settings::set_rtt_ms(ms);
                    }
                    _ => {
                        eprintln!("--rtt: expected non-negative milliseconds, got {v:?}");
                        std::process::exit(2);
                    }
                }
            }
            "--result" => result = args.next().map(PathBuf::from),
            "--demo" => demo = true,
            "--headless" => headless = true,
            "--no-render" => {
                headless = true;
                no_render = true;
            }
            "--device-scale" => {
                let v = args.next().unwrap_or_default();
                match offscreen::parse_device_scale(&v) {
                    Some(s) => device_scale = Some(s),
                    None => {
                        eprintln!("--device-scale: can't read {v:?} (a scale above 0, at most 8: 1.5, 2)");
                        std::process::exit(2);
                    }
                }
            }
            "--show-core-ui" => show_core_ui = Some(true),
            "--hide-core-ui" | "--no-core-ui" => show_core_ui = Some(false),
            // (read at the start of main)
            "--audio" | "--play" | "--play-only" | "--no-ui" => {}
            "-h" | "--help" => {
                println!("usage: rustudio-player [PLACE] [--clients N | --play-multi N] [--luau server|client[:N] FILE@S] [--headless | --no-render] [--device-scale S] [--seconds N] [--result FILE]");
                println!("       rustudio-player [PLACE] --play-host IP:PORT --play-invite NEW_FILE");
                println!("       rustudio-player --play-connect IP:PORT --play-invite FILE");
                println!("       rustudio-player --standalone-payload FILE [--port N]  (dev override; exported games embed the payload)");
                println!("       exported game [--debug-logs] [--port N]  (--debug-logs: print logs and write standalone.log beside the exe; off by default)");
                return Ok(());
            }
            _ if a.starts_with("--") => {
                eprintln!("unknown option {a}");
                std::process::exit(2);
            }
            _ => open = Some(PathBuf::from(a)),
        }
    }
    // Standalone payload in this exe (or the dev override): menu/server
    // runtime instead of the plain player. Detection also enters engine
    // standalone mode (IsStudio false, offline assets, DataStore dir).
    let standalone = match crate::standalone::detect(standalone_payload.clone(), standalone_port, debug_logs) {
        Ok(app) => app.map(Box::new),
        Err(e) => {
            eprintln!("Standalone: {e}");
            std::process::exit(2);
        }
    };
    if standalone.as_ref().is_some_and(|app| app.is_server_template()) {
        {
            // A Server standalone is a console program: exports patch
            // the PE subsystem to CUI, but an older/GUI-subsystem exe
            // (or one launched from Explorer) would run invisibly in
            // the background with no logs and no stdin. Attach to the
            // parent console or allocate one before anything prints.
            // The client template stays GUI with no console.
            ensure_server_console(
                standalone
                    .as_ref()
                    .map(|app| app.window_title())
                    .as_deref()
                    .unwrap_or("Server"),
            );
            rustudio_core::load_trace::init();
            // Crash reporting is installed gated by Debug logs
            // after re-detection on the server thread (never the
            // shared studio crash directory).
            let _ = rustudio_engine::runtime::process_start();
            rustudio_engine::runtime::luau_flags();
            // Run the server on a large-stack thread (the Windows
            // main thread's 1 MiB overflowed on TeleportService);
            // the app is re-detected there because Game is !Send.
            drop(standalone);
            std::process::exit(crate::standalone::run_server_on_large_stack(
                standalone_payload,
                standalone_port,
                debug_logs,
            ));
        }
    }
    if device_scale.is_some() && !headless { invalid("--device-scale: only with --headless or --no-render (a window takes its display's scale)"); }
    if invite.is_some() && network_addr.is_none() { invalid("--play-invite requires --play-host or --play-connect"); }
    let network = network_addr.map(|(hosting, addr)| {
        let path = invite.as_ref().unwrap_or_else(|| invalid("--play-invite FILE is required"));
        if multi_clients.is_some() { invalid("network players join individually, omit --play-multi and --clients"); }
        if hosting {
            Network::host(addr, path)
        } else {
            if open.is_some() || demo { invalid("the place comes from the host"); }
            let key = std::fs::read_to_string(path).unwrap_or_else(|e| invalid(&e.to_string()));
            Network::connect(addr, &key)
        }.unwrap_or_else(|e| invalid(&e))
    });
    if headless && !argv.iter().any(|a| a == "--audio") && std::env::var_os("RUSTUDIO_NO_AUDIO").is_none() {
        std::env::set_var("RUSTUDIO_NO_AUDIO", "1");
    }
    if headless && std::env::var_os("DISABLE_LSFGVK").is_none() {
        std::env::set_var("DISABLE_LSFGVK", "1");
    }
    let place_context = std::env::var("RUSTUDIO_PLACE_CONTEXT").ok().and_then(|v| v.parse().ok())
        .or_else(|| {
            let origin = open.as_ref()?.parent()?.join("origin.json");
            let text = std::fs::read_to_string(origin).ok()?;
            serde_json::from_str::<serde_json::Value>(&text).ok()?.get("place_id")?.as_u64()
        });
    if let Some(place) = place_context {
        rustudio_account::session::set_place_context(place);
    }
    rustudio_core::load_trace::init();
    match &standalone {
        // Exported game: crash reports gated by Debug logs, only
        // beside the exe — never the shared studio crash directory.
        Some(app) => app.install_crash_handler(),
        None => rustudio_core::crash::install(),
    }
    let _ = rustudio_engine::runtime::process_start();
    rustudio_engine::runtime::luau_flags();
    rustudio_render::matpack::init_from_env();
    // Standalone: settings are memory-only, never the rustudio appdata
    // file, whatever the environment says about layout.
    rustudio_core::rustudio_settings::init(
        standalone.is_none() && std::env::var_os("RUSTUDIO_LAYOUT").is_some(),
    );
    if profile_capture.is_none() {
        rustudio_core::profiler::load_saved_config();
    }
    // A place played from the start: its client's CoreScripts decode while
    // the window makes its GPU device.
    #[cfg(not(target_arch = "wasm32"))]
    if open.is_some() {
        crate::play::prefetch_for_play();
    }
    if let Some(dt) = fixed_dt {
        rustudio_core::sim_clock::enable(dt);
    }
    demo |= standalone.is_none() && network.is_none() && screenshot.is_some() && open.is_none();
    let (show_core_gui, show_core_gui_explicit) = crate::run_harness::resolve_show_core_gui(
        show_core_ui,
        std::env::var("RUSTUDIO_SHOW_CORE_UI").ok().as_deref(),
        headless,
    );
    let run = RunHarness {
            shot_after,
            log_out,
            input: HarnessInput { actions, pointer: None, shift: false, mods: egui::Modifiers::NONE },
            started: rustudio_core::sim_clock::now(),
            held: 0.0,
            screenshot,
            screenshot_requested: false,
            start_play: standalone.is_none(),
            camera,
            shots,
            shot_next: 0,
            shot_lines: Vec::new(),
            from_play,
            play_started: None,
            playtest_only: false,
            playtest_seen: false,
            play_game_time: None,
            frame_ms: Vec::new(),
            last_frame: None,
            no_ui: true,
            no_render,
            show_core_gui,
            show_core_gui_explicit,
            end_after: (seconds_given && bench.is_none() && profile_capture.is_none()).then_some(seconds),
            fail_on_error,
            result,
            end_value: None,
            run_frames: Vec::new(),
            run_last: None,
            run_playing: false,
            finished: false,
            bench: bench.map(|out| {
                let label = open
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "new place".into());
                rustudio_core::bench::Bench::new(Some(out), &label, true, seconds)
            }),
            profile: profile_capture.map(|out| rustudio_core::profiler::cli::CliCapture::new(out, seconds, true, profile_instr)),
    };
    let bench_mode = run.bench.is_some() || rustudio_core::sim_clock::on();
    let (width, height) = window_arg(&argv)
        .unwrap_or(if run.bench.is_some() { (1265, 900) } else { (1600, 900) });
    let wgpu_options = offscreen::wgpu_options(bench_mode);
    if headless {
        let code = offscreen::run(
            wgpu_options,
            // (RUSTUDIO_HEADLESS_HZ paces a bench too: frame work at a display's rate)
            offscreen::Options {
                size: [width, height],
                render: !no_render,
                paced: !bench_mode || std::env::var_os("RUSTUDIO_HEADLESS_HZ").is_some(),
                scale: device_scale.unwrap_or(1.0),
            },
            move |ctx, rs| PlayerApp::new(ctx, rs, None, open, run, demo, multi_clients, network, standalone),
            PlayerApp::frame,
            |_| false,
        );
        drain_render_thread();
        std::process::exit(code.max(EXIT_CODE.load(std::sync::atomic::Ordering::Relaxed)));
    }
    // A window a person plays in (not a scripted, timed or measured run).
    if run.bench.is_none()
        && run.profile.is_none()
        && run.screenshot.is_none()
        && run.shots.is_empty()
        && run.input.actions.is_empty()
        && run.result.is_none()
        && run.end_after.is_none()
        && !run.fail_on_error
        && !rustudio_core::sim_clock::on()
    {
        rustudio_engine::microphone::shared().arm();
    }
    // The standalone player has no redraw pacing of its own (the editor's
    // native_loop.rs paces mailbox frames): it keeps vsync.
    let mut wgpu_options = wgpu_options;
    if !bench_mode {
        wgpu_options.surface.present_mode = eframe::egui_wgpu::wgpu::PresentMode::AutoVsync;
    }
    let mut viewport =
        egui::ViewportBuilder::default().with_inner_size([width as f32, height as f32]);
    if let Some(icon) = standalone.as_ref().and_then(|app| app.window_icon()) {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions {
        renderer: eframe::Renderer::Wgpu,
        viewport,
        wgpu_options,
        ..Default::default()
    };
    let title = standalone
        .as_ref()
        .map(|app| app.window_title())
        .unwrap_or_else(|| "rustudio-player".to_string());
    let result = eframe::run_native(&title, options, Box::new(move |cc| {
        use eframe::egui_wgpu::wgpu::rwh::{HasWindowHandle, RawWindowHandle};
        let wayland = cc.window_handle().ok().map(|h| matches!(h.as_raw(), RawWindowHandle::Wayland(_)));
        Ok(Box::new(PlayerApp::new(&cc.egui_ctx, cc.wgpu_render_state.clone(), wayland, open, run, demo, multi_clients, network, standalone)))
    }));
    drain_render_thread();
    let code = EXIT_CODE.load(std::sync::atomic::Ordering::Relaxed);
    if code != 0 {
        std::process::exit(code);
    }
    result
}

/// The render thread finishes what it was handed before the process exits,
/// and worker threads using the device (the light grid's uploads, pipeline
/// builds, world-GUI mips) are refused new work and waited for: exit
/// handlers tearing the GPU device down under a job still freeing or
/// creating buffers crashed the driver at exit. A job's panic, re-raised by
/// `wait`, doesn't stop the exit.
fn drain_render_thread() {
    let _ = std::panic::catch_unwind(rustudio_render::render_thread::wait);
    let limit = std::time::Duration::from_secs_f32(rustudio_core::mech::GPU_WORKER_EXIT_WAIT_S);
    if !rustudio_render::render_thread::quiesce(limit) {
        eprintln!("rustudio: a GPU worker was still busy at exit");
    }
}

fn window_arg(argv: &[String]) -> Option<(u32, u32)> {
    let i = argv.iter().position(|a| a == "--window")?;
    let (w, h) = argv.get(i + 1)?.split_once('x')?;
    Some((w.parse().ok()?, h.parse().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustudio_engine::runtime::Side;

    /// Single-frame key taps (pressed and released within one `RawInput`, like
    /// `--key Backtick@T` or a quick user tap) must reach `UserInputService.InputBegan`
    /// in the same `play_tick` frame as held keys when `game_keys` runs before `play_tick`.
    #[test]
    fn single_frame_key_tap_reaches_same_play_tick_as_held_key() {
        let mut game = Game::new(None);
        game.fixed_dt = Some(1.0 / 60.0);
        game.start_play(RunMode::Play, &mut (), false, None);
        let ctx = egui::Context::default();
        for _ in 0..10 {
            game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
        }
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local uis = game:GetService("UserInputService")
                _G.seen = {}
                uis.InputBegan:Connect(function(inp)
                    table.insert(_G.seen, inp.KeyCode.Name)
                end)
            "#),
            None
        );

        let mut raw = egui::RawInput { focused: true, ..Default::default() };
        // Held key W + single-frame tap E in the same RawInput.
        raw.events.push(egui::Event::Key {
            key: egui::Key::W,
            physical_key: Some(egui::Key::W),
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        });
        raw.events.push(egui::Event::Key {
            key: egui::Key::E,
            physical_key: Some(egui::Key::E),
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        });
        raw.events.push(egui::Event::Key {
            key: egui::Key::E,
            physical_key: Some(egui::Key::E),
            pressed: false,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        });
        game.phys.ingest(&raw);
        ctx.begin_pass(raw);
        game.game_keys(&ctx, true);
        game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
        ctx.end_pass().textures_delta.clear();

        assert_eq!(
            game.run_luau(Side::Client, r#"
                local hasW, hasE = false, false
                for _, k in _G.seen do
                    if k == "W" then hasW = true end
                    if k == "E" then hasE = true end
                end
                assert(hasW and hasE, "expected both W and E in same frame, got: " .. table.concat(_G.seen, ","))
            "#),
            None
        );
    }
}
