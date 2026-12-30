//! Shared library (`cdylib`) entry point for the Android `.apk` bundle (`tools/android/`).
//!
//! `android-activity`'s `native-activity` backend exports `ANativeActivity_onCreate`,
//! spawns the Rust thread, and calls `android_main(app)`. We initialize the JNI
//! bridge (`rustudio_core::android_ffi`), diagnostic logging (studio:
//! logcat plus a session file; exported standalone: logcat only, never
//! a session file), and early-release telemetry (studio only) before handing
//! `app` to `rustudio::run_android` — or, when the APK carries an
//! exported standalone payload asset, to
//! `rustudio::run_android_standalone` (the game menu, never the
//! studio). The bare template APK has no payload and boots the
//! studio; contents/gameasseting are copied into the APK only at
//! export time.

#![cfg(target_os = "android")]

use std::io::Read as _;
use std::path::PathBuf;

use android_activity::AndroidApp;

#[global_allocator]
static ALLOC: rustudio_core::profiler::alloc::CountingAlloc =
    rustudio_core::profiler::alloc::CountingAlloc;

/// Reads one APK asset by its asset-manager name (`contents/...`).
/// `None` only when the APK does not carry it; a present asset
/// that cannot be read is `Some(Err(..))` — conflating the two
/// made a corrupt payload look absent and silently boot the
/// studio instead of reporting the failure.
fn read_apk_asset(app: &AndroidApp, name: &str) -> Option<Result<Vec<u8>, String>> {
    let cname = match std::ffi::CString::new(name) {
        Ok(cname) => cname,
        Err(e) => return Some(Err(format!("asset name {name:?}: {e}"))),
    };
    let mut asset = app.asset_manager().open(&cname)?;
    let mut bytes = Vec::with_capacity(asset.length());
    Some(
        asset
            .read_to_end(&mut bytes)
            .map(|_| bytes)
            .map_err(|e| format!("reading APK asset {name}: {e}")),
    )
}

/// The exported standalone payload in this APK, with the contents
/// and gameasseting entries the exporter copied in merged back into
/// it. `Ok(None)` for the studio / bare template (no payload asset);
/// a payload asset that is present but unreadable, corrupt, or
/// missing a listed contents/gameasseting entry is an error — the
/// game must never silently fall back to booting the studio.
fn standalone_payload(
    app: &AndroidApp,
) -> Result<Option<rustudio_standalone::Payload>, String> {
    // Anchor the payload key slot in this native lib: the exporter
    // patches the session key into it, and the unpack below recovers
    // it from the running lib.
    let _ = std::hint::black_box(rustudio_standalone::unpatched_key_slot());
    let Some(frame) = read_apk_asset(app, "standalone-payload.bin") else {
        log::info!(target: "rustudio::android", "phase: no standalone payload asset (studio/template APK)");
        return Ok(None);
    };
    let frame = frame?;
    log::info!(
        target: "rustudio::android",
        "phase: standalone payload asset present ({} bytes), unpacking",
        frame.len()
    );
    let mut payload = rustudio_standalone::unpack_payload_frame_own_slot(&frame)
        .map_err(|e| format!("standalone payload: {e}"))?;
    log::info!(
        target: "rustudio::android",
        "phase: standalone payload unpack ok ({} contents, {} gameasseting entries listed)",
        payload.manifest.apk_contents.len(),
        payload.manifest.apk_gameasseting.len()
    );
    for rel in payload.manifest.apk_contents.clone() {
        let bytes = read_apk_asset(app, &format!("contents/{rel}"))
            .ok_or_else(|| {
                format!("standalone contents entry contents/{rel} is missing from the APK")
            })??;
        payload.contents.push((rel, bytes));
    }
    for rel in payload.manifest.apk_gameasseting.clone() {
        let bytes = read_apk_asset(app, &format!("contents/gameasseting/{rel}"))
            .ok_or_else(|| {
                format!(
                    "standalone game asset contents/gameasseting/{rel} is missing from the APK"
                )
            })??;
        payload.assets.push((rel, bytes));
    }
    Ok(Some(payload))
}

#[no_mangle]
pub fn android_main(app: AndroidApp) {
    // Logger first, before anything can fail: provisional
    // logcat-only (errors/warnings + phase markers, no file)
    // until the payload check below decides studio (session
    // file) vs exported standalone (logcat-only for good).
    rustudio_core::diagnostics::init_logcat_early();
    log::info!(target: "rustudio::android", "phase: android_main entered");
    rustudio_core::profiler::alloc::CountingAlloc::mark_installed();
    rustudio_core::profiler::set_build(option_env!("RUSTUDIO_GIT_SHA").unwrap_or(""));

    let files_dir = match app.internal_data_path() {
        Some(dir) => dir,
        None => {
            let fallback = PathBuf::from("/data/local/tmp/rustudio");
            log::warn!(
                target: "rustudio::android",
                "internal_data_path unavailable; falling back to {}",
                fallback.display()
            );
            fallback
        }
    };
    let cache_dir = files_dir
        .parent()
        .map(|p| p.join("cache"))
        .unwrap_or_else(|| files_dir.join("cache"));
    let resource_dir = files_dir.join("resources");

    for dir in [&files_dir, &cache_dir] {
        if let Err(e) = std::fs::create_dir_all(dir) {
            // Not fatal here (later storage use reports its own
            // error), but never silent: a read-only files dir is
            // exactly the kind of startup failure logcat must show.
            log::warn!(
                target: "rustudio::android",
                "creating {} failed: {e}",
                dir.display()
            );
        }
    }

    // Ensure `HOME` / XDG fallbacks point to app-private writable storage.
    // SAFETY: called once on the single startup thread before worker threads spawn.
    unsafe {
        std::env::set_var("HOME", &files_dir);
        std::env::set_var("TMPDIR", &cache_dir);
    }

    // SAFETY: `vm_as_ptr` and `activity_as_ptr` are valid for the lifetime of `AndroidApp`.
    unsafe {
        rustudio_core::android_ffi::init(
            app.vm_as_ptr(),
            app.activity_as_ptr(),
            files_dir.clone(),
            cache_dir,
            resource_dir,
        );
    }

    // On Android 11 the x86 ARM translator aborts in vkGetPhysicalDeviceProperties2
    // on VkPhysicalDeviceSubgroupSizeControlProperties (1000225000), before
    // wgpu can return an error. Select GLES in the guest before any GPU probe.
    #[cfg(target_arch = "arm")]
    if std::env::var_os("WGPU_BACKEND").is_none()
        && rustudio_core::android_ffi::primary_abi().starts_with("x86")
    {
        // SAFETY: still on the startup thread, before spawning workers as above.
        unsafe { std::env::set_var("WGPU_BACKEND", "gl") };
    }

    rustudio_core::thermal::init();

    // Exported standalone APKs boot the game shell; only an APK
    // with no payload asset (studio / bare template) boots the
    // studio. A broken payload is an error screen, never studio.
    let standalone = match standalone_payload(&app) {
        Ok(payload) => payload,
        Err(error) => {
            // A payload was present but broken: this is an
            // exported game, so lock logcat-only (no session
            // file, no telemetry) before reporting.
            rustudio_core::diagnostics::init_logcat_only(false);
            log::error!(target: "rustudio::android", "phase: standalone payload failed: {error}");
            rustudio_core::android_ffi::alert_blocking(
                "This game could not start",
                &format!("The standalone payload in this APK could not be opened:\n\n{error}"),
            );
            log::info!(target: "rustudio::android", "phase: android_main exiting after payload failure");
            return;
        }
    };
    if let Some(payload) = &standalone {
        // Exported game: logcat always (errors + phases; full
        // Info only when the profile's Debug logs is on), and
        // no diagnostic log file — `standalone.log` in
        // app-private storage remains the only opt-in file,
        // gated by the same setting in the player.
        let debug_logs = payload.manifest.profile.debug_logs;
        rustudio_core::diagnostics::init_logcat_only(debug_logs);
        log::info!(
            target: "rustudio::android",
            "phase: standalone detected (debug_logs={debug_logs}); logcat-only logging, no session log file"
        );
    }
    if standalone.is_none() {
        // Studio diagnostics only: an exported game writes no log
        // files unless its Debug logs setting is on (then only
        // `standalone.log` in app-private storage).
        rustudio_core::diagnostics::init();
        log::info!(
            target: "rustudio::android",
            "Starting Rustudio Android (sid={}, test_loop={})",
            rustudio_core::android_telemetry::session_id(),
            rustudio_core::android_ffi::is_test_loop(),
        );
        // Studio telemetry only: an exported game must not
        // auto-upload studio diagnostics.
        rustudio_core::android_telemetry::init(
            env!("CARGO_PKG_VERSION"),
            option_env!("RUSTUDIO_GIT_SHA").or(option_env!("RUSTUDIO_GIT")),
        );
    }
    let result = match standalone {
        Some(payload) => {
            let storage_dir = files_dir.join("standalone");
            if let Err(e) = std::fs::create_dir_all(&storage_dir) {
                log::error!(
                    target: "rustudio::android",
                    "phase: creating standalone storage {} failed: {e}",
                    storage_dir.display()
                );
            }
            log::info!(target: "rustudio::android", "phase: starting standalone event loop");
            rustudio::run_android_standalone(app, payload, storage_dir)
        }
        None => {
            log::info!(target: "rustudio::android", "phase: starting studio event loop");
            rustudio::run_android(app).map_err(|e| e.to_string())
        }
    };
    match result {
        Ok(()) => {
            log::info!(target: "rustudio::android", "phase: Rustudio Android exited cleanly");
            rustudio_core::android_telemetry::flush_now();
        }
        Err(error) => {
            log::error!(target: "rustudio::android", "phase: Rustudio Android startup or event loop failed: {error}");
            rustudio_core::android_telemetry::flush_now();
            let mut body = format!("Rustudio could not start:\n\n{error}");
            if let Some(log_path) = rustudio_core::diagnostics::path() {
                body.push_str(&format!("\n\nDiagnostic log:\n{}", log_path.display()));
            }
            // Blocking: returning now would tear the activity
            // down under the dialog (silent close).
            rustudio_core::android_ffi::alert_blocking("Rustudio failed to start", &body);
            log::info!(target: "rustudio::android", "phase: android_main exiting after startup failure");
        }
    }
}

#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub extern "C" fn Java_io_github_rippelz_rustudio_RustudioActivity_nativeMouseCapture(
    _env: *mut std::ffi::c_void,
    _class: *mut std::ffi::c_void,
    action: i32,
    dx: f32,
    dy: f32,
    button_state: i32,
    action_button: i32,
    scroll_x: f32,
    scroll_y: f32,
    abs_x: f32,
    abs_y: f32,
    is_captured: u8,
) {
    rustudio::virtual_mouse::on_mouse_capture(
        action,
        dx,
        dy,
        button_state,
        action_button,
        scroll_x,
        scroll_y,
        abs_x,
        abs_y,
        is_captured != 0,
    );
}

#[no_mangle]
pub extern "C" fn Java_io_github_rippelz_rustudio_RustudioActivity_nativeHardwareMouseDetected(
    _env: *mut std::ffi::c_void,
    _class: *mut std::ffi::c_void,
    active: u8,
) {
    rustudio::virtual_mouse::on_hardware_mouse_detected(active != 0);
}

#[no_mangle]
pub extern "C" fn Java_io_github_rippelz_rustudio_RustudioActivity_nativePointerCaptureChanged(
    _env: *mut std::ffi::c_void,
    _class: *mut std::ffi::c_void,
    has_capture: u8,
) {
    rustudio::virtual_mouse::on_pointer_capture_changed(has_capture != 0);
}

#[no_mangle]
pub extern "C" fn Java_io_github_rippelz_rustudio_RustudioActivity_nativeWindowMetrics(
    _env: *mut std::ffi::c_void,
    _class: *mut std::ffi::c_void,
    l: f32,
    t: f32,
    r: f32,
    b: f32,
    ime_h: f32,
) {
    rustudio_core::android_ffi::on_window_metrics(l, t, r, b, ime_h);
}

#[no_mangle]
pub extern "C" fn Java_io_github_rippelz_rustudio_RustudioActivity_nativeInputBlurred(
    _env: *mut std::ffi::c_void,
    _class: *mut std::ffi::c_void,
) {
    rustudio_core::android_ffi::on_input_blurred();
}

#[no_mangle]
pub extern "C" fn Java_io_github_rippelz_rustudio_RustudioActivity_nativeImeEventsDirty(
    _env: *mut std::ffi::c_void,
    _class: *mut std::ffi::c_void,
) {
    rustudio_core::android_ffi::on_ime_events_dirty();
}

#[no_mangle]
pub extern "C" fn Java_io_github_rippelz_rustudio_RustudioActivity_nativePendingOpenDirty(
    _env: *mut std::ffi::c_void,
    _class: *mut std::ffi::c_void,
) {
    rustudio_core::android_ffi::on_pending_open_dirty();
}

#[no_mangle]
pub extern "C" fn Java_io_github_rippelz_rustudio_RustudioActivity_nativeExportOutcome(
    env: *mut std::ffi::c_void,
    _class: *mut std::ffi::c_void,
    id: *mut std::ffi::c_void,
    code: i32,
    detail: *mut std::ffi::c_void,
) {
    // SAFETY: the JVM passes this thread's `JNIEnv` and valid local references.
    unsafe { rustudio_core::android_ffi::on_export_outcome(env, id, code, detail) };
}

#[no_mangle]
pub extern "C" fn Java_io_github_rippelz_rustudio_RustudioActivity_nativeHardwareKeyboardChanged(
    _env: *mut std::ffi::c_void,
    _class: *mut std::ffi::c_void,
    active: u8,
) {
    rustudio_core::android_ffi::on_hardware_keyboard_changed(active != 0);
}

#[no_mangle]
pub extern "C" fn Java_io_github_rippelz_rustudio_RustudioActivity_nativeLowMemory(
    _env: *mut std::ffi::c_void,
    _class: *mut std::ffi::c_void,
) {
    rustudio_core::android_ffi::set_low_memory(true);
}

#[no_mangle]
pub extern "C" fn Java_io_github_rippelz_rustudio_RustudioActivity_nativeHasClipboardText(
    _env: *mut std::ffi::c_void,
    _class: *mut std::ffi::c_void,
    has_text: u8,
) {
    rustudio_core::android_ffi::on_has_clipboard_text(has_text != 0);
}

#[no_mangle]
pub extern "C" fn Java_io_github_rippelz_rustudio_RustudioActivity_nativeThermalStatusChanged(
    _env: *mut std::ffi::c_void,
    _class: *mut std::ffi::c_void,
    status: i32,
) {
    rustudio_core::thermal::on_platform_status_changed(status);
}

#[no_mangle]
pub extern "C" fn Java_io_github_rippelz_rustudio_RustudioActivity_nativeDisplayRefreshHz(
    _env: *mut std::ffi::c_void,
    _class: *mut std::ffi::c_void,
    hz: f32,
) {
    rustudio_core::android_ffi::on_display_refresh_hz(hz);
}
