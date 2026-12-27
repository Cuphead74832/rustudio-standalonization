//! Shared library (`cdylib`) entry point for the Android `.apk` bundle (`tools/android/`).
//!
//! `android-activity`'s `native-activity` backend exports `ANativeActivity_onCreate`,
//! spawns the Rust thread, and calls `android_main(app)`. We initialize the JNI
//! bridge (`rustudio_core::android_ffi`), diagnostic logging (teed to both
//! `logcat` and external `Logs/`), and early-release telemetry before handing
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

/// Reads one APK asset by its asset-manager name (`contents/...`),
/// or `None` when the APK does not carry it.
fn read_apk_asset(app: &AndroidApp, name: &str) -> Option<Vec<u8>> {
    let cname = std::ffi::CString::new(name).ok()?;
    let mut asset = app.asset_manager().open(&cname)?;
    let mut bytes = Vec::with_capacity(asset.length());
    asset.read_to_end(&mut bytes).ok()?;
    Some(bytes)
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
        return Ok(None);
    };
    let mut payload = rustudio_standalone::unpack_payload_frame_own_slot(&frame)
        .map_err(|e| format!("standalone payload: {e}"))?;
    for rel in payload.manifest.apk_contents.clone() {
        let bytes = read_apk_asset(app, &format!("contents/{rel}")).ok_or_else(|| {
            format!("standalone contents entry contents/{rel} is missing from the APK")
        })?;
        payload.contents.push((rel, bytes));
    }
    for rel in payload.manifest.apk_gameasseting.clone() {
        let bytes = read_apk_asset(app, &format!("contents/gameasseting/{rel}"))
            .ok_or_else(|| {
                format!(
                    "standalone game asset contents/gameasseting/{rel} is missing from the APK"
                )
            })?;
        payload.assets.push((rel, bytes));
    }
    Ok(Some(payload))
}

#[no_mangle]
pub fn android_main(app: AndroidApp) {
    rustudio_core::profiler::alloc::CountingAlloc::mark_installed();
    rustudio_core::profiler::set_build(option_env!("RUSTUDIO_GIT_SHA").unwrap_or(""));

    let files_dir = app
        .internal_data_path()
        .unwrap_or_else(|| PathBuf::from("/data/local/tmp/rustudio"));
    let cache_dir = files_dir
        .parent()
        .map(|p| p.join("cache"))
        .unwrap_or_else(|| files_dir.join("cache"));
    let resource_dir = files_dir.join("resources");

    let _ = std::fs::create_dir_all(&files_dir);
    let _ = std::fs::create_dir_all(&cache_dir);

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
            log::error!(target: "rustudio::android", "Standalone payload failed: {error}");
            rustudio_core::android_telemetry::flush_now();
            rustudio_core::android_ffi::alert(
                "This game could not start",
                &format!("The standalone payload in this APK could not be opened:\n\n{error}"),
            );
            return;
        }
    };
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
            rustudio::run_android_standalone(app, payload, storage_dir)
        }
        None => rustudio::run_android(app).map_err(|e| e.to_string()),
    };
    match result {
        Ok(()) => {
            log::info!(target: "rustudio::android", "Rustudio Android exited cleanly");
            rustudio_core::android_telemetry::flush_now();
        }
        Err(error) => {
            log::error!(target: "rustudio::android", "Rustudio Android startup or event loop failed: {error}");
            rustudio_core::android_telemetry::flush_now();
            let mut body = format!("Rustudio could not start:\n\n{error}");
            if let Some(log_path) = rustudio_core::diagnostics::path() {
                body.push_str(&format!("\n\nDiagnostic log:\n{}", log_path.display()));
            }
            rustudio_core::android_ffi::alert("Rustudio failed to start", &body);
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
