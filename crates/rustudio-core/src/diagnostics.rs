//! Per-process diagnostic logs for desktop support.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, SyncSender};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

const MAX_BYTES: u64 = 4 * 1024 * 1024;
const RETENTION: Duration = Duration::from_secs(14 * 24 * 60 * 60);
const LOG_QUEUE_CAP: usize = 1024;

static SESSION: OnceLock<Session> = OnceLock::new();
/// Logcat-only mode (exported standalone games): the logger is
/// installed so errors/warnings and startup phases reach logcat,
/// but no session log file is ever created. `LOGCAT_ONLY_LOCKED`
/// is set once the standalone payload is confirmed; before that
/// (payload still being read) a studio boot may still upgrade to
/// the full session-file logger via `init`.
static LOGCAT_ONLY: AtomicBool = AtomicBool::new(false);
static LOGCAT_ONLY_LOCKED: AtomicBool = AtomicBool::new(false);
/// In logcat-only mode, full Info logging (instead of just
/// errors/warnings plus `rustudio::android` phase markers) —
/// only when the export profile's Debug logs setting is on.
static LOGCAT_FULL_INFO: AtomicBool = AtomicBool::new(false);

// wgpu-hal logs the allocator failure and then reports only "Device is lost"
// through wgpu. Capture it before asynchronous log delivery or queue overflow.
static GPU_ALLOCATOR_ERROR: Mutex<Option<String>> = Mutex::new(None);

pub fn take_gpu_allocator_error() -> Option<String> {
    GPU_ALLOCATOR_ERROR.lock().ok()?.take()
}

enum LogCmd {
    Record {
        level: ::log::Level,
        target: String,
        text: String,
        flush: bool,
    },
    Flush,
}

struct Session {
    path: PathBuf,
    writer: Arc<Mutex<BufWriter<File>>>,
    tx: Option<SyncSender<LogCmd>>,
}

fn dir() -> PathBuf {
    crate::paths::logs()
}

pub fn path() -> Option<&'static Path> {
    SESSION.get().map(|session| session.path.as_path())
}

pub fn open_folder() -> io::Result<()> {
    let dir = dir();
    fs::create_dir_all(&dir)?;
    if std::env::var_os("RUSTUDIO_NO_OPEN").is_none() {
        crate::platform::open_path(&dir)?;
    }
    Ok(())
}

fn create_session() -> io::Result<Session> {
    let dir = dir();
    fs::create_dir_all(&dir)?;
    for entry in fs::read_dir(&dir)?.flatten() {
        let name = entry.file_name();
        if name
            .to_str()
            .is_some_and(|s| s.starts_with("rustudio-") && s.ends_with(".log"))
            && entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|modified| modified.elapsed().ok())
                .is_some_and(|age| age > RETENTION)
        {
            let _ = fs::remove_file(entry.path());
        }
    }

    let stamp = chrono::Utc::now().format("%Y%m%d-%H%M%S-%3f");
    let path = dir.join(format!("rustudio-{stamp}-{}.log", std::process::id()));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(&path)?;
    let writer = Arc::new(Mutex::new(BufWriter::with_capacity(16 * 1024, file)));
    let (tx, rx) = mpsc::sync_channel::<LogCmd>(LOG_QUEUE_CAP);
    let bg_writer = Arc::clone(&writer);
    let spawned = std::thread::Builder::new()
        .name("rustudio-log".into())
        .spawn(move || {
            let mut dirty = false;
            loop {
                let msg = if dirty {
                    match rx.recv_timeout(Duration::from_millis(500)) {
                        Ok(m) => Some(m),
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            if let Ok(mut w) = bg_writer.lock() {
                                let _ = w.flush();
                            }
                            dirty = false;
                            continue;
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                } else {
                    match rx.recv() {
                        Ok(m) => Some(m),
                        Err(_) => break,
                    }
                };
                if let Some(cmd) = msg {
                    match cmd {
                        LogCmd::Record { level, target, text, flush } => {
                            if let Ok(mut w) = bg_writer.lock() {
                                write_record(&mut w, level, &target, &text);
                                if flush {
                                    let _ = w.flush();
                                    dirty = false;
                                } else {
                                    dirty = true;
                                }
                            }
                        }
                        LogCmd::Flush => {
                            if let Ok(mut w) = bg_writer.lock() {
                                let _ = w.flush();
                            }
                            dirty = false;
                        }
                    }
                }
            }
            if let Ok(mut w) = bg_writer.lock() {
                let _ = w.flush();
            }
        })
        .is_ok();
    Ok(Session {
        path,
        writer,
        tx: spawned.then_some(tx),
    })
}

fn install_logger() {
    if ::log::set_logger(&DiagnosticLogger).is_ok() {
        ::log::set_max_level(::log::LevelFilter::Info);
    }
}

pub fn init() {
    if SESSION.get().is_some() || LOGCAT_ONLY_LOCKED.load(Ordering::Acquire) {
        // Already running, or an exported standalone locked us to
        // logcat-only: never create a session log file for it.
        return;
    }
    // Studio boot after the provisional early logcat logger:
    // upgrade to the session file (logcat keeps working, the
    // logger itself is already installed).
    LOGCAT_ONLY.store(false, Ordering::Release);
    match create_session() {
        Ok(session) => {
            if SESSION.set(session).is_ok() {
                install_logger();
            }
        }
        Err(error) => {
            eprintln!("Could not create a diagnostic log: {error}");
            // Android only: still install the logger so logcat
            // keeps the errors even without a session file.
            // Desktop behavior is unchanged.
            #[cfg(target_os = "android")]
            install_logger();
        }
    }
}

/// Provisional logcat-only logger for the very start of
/// `android_main`, before it is known whether this APK is the
/// studio or an exported standalone game. Errors/warnings and
/// `rustudio::android` phase markers reach logcat; no file is
/// written. A later `init` (studio) upgrades to a session file,
/// a later `init_logcat_only` (standalone) locks file logging
/// off for the process.
pub fn init_logcat_early() {
    if SESSION.get().is_some() || LOGCAT_ONLY_LOCKED.load(Ordering::Acquire) {
        return;
    }
    LOGCAT_ONLY.store(true, Ordering::Release);
    install_logger();
}

/// Logcat-only logger for an exported standalone game: always
/// installed (so GPU fallbacks and startup failures are visible
/// in logcat under the `Rustudio` tag), never a session log
/// file. The only log file an exported game may write is
/// `standalone.log`, gated by the profile's Debug logs setting
/// elsewhere; `debug_logs` here only widens logcat from
/// errors/warnings + phase markers to full Info.
pub fn init_logcat_only(debug_logs: bool) {
    if SESSION.get().is_some() {
        return;
    }
    LOGCAT_FULL_INFO.store(debug_logs, Ordering::Release);
    LOGCAT_ONLY.store(true, Ordering::Release);
    LOGCAT_ONLY_LOCKED.store(true, Ordering::Release);
    install_logger();
}

/// Whether a record is kept, given the logging mode. Pure so
/// the standalone filter is unit-testable off-device.
fn record_enabled(level: ::log::Level, target: &str, logcat_only: bool, full_info: bool) -> bool {
    let graphics = ["wgpu", "naga", "egui_wgpu", "eframe"]
        .iter()
        .any(|t| target.starts_with(t));
    if logcat_only && !full_info {
        // Exported game, Debug logs off: every error/warning
        // (including the graphics stack's) plus the startup
        // phase markers, nothing else.
        return level <= ::log::Level::Warn && (target.starts_with("rustudio") || graphics)
            || level == ::log::Level::Info && target == "rustudio::android";
    }
    level <= ::log::Level::Info && target.starts_with("rustudio")
        // The graphics stack's warnings and errors: a lost device or a
        // refused allocation is otherwise only a panic with no cause.
        || level <= ::log::Level::Warn && graphics
}

struct DiagnosticLogger;

impl ::log::Log for DiagnosticLogger {
    fn enabled(&self, metadata: &::log::Metadata<'_>) -> bool {
        record_enabled(
            metadata.level(),
            metadata.target(),
            LOGCAT_ONLY.load(Ordering::Relaxed),
            LOGCAT_FULL_INFO.load(Ordering::Relaxed),
        )
    }

    fn log(&self, record: &::log::Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let text = record.args().to_string();
        if record.level() == ::log::Level::Error && record.target() == "wgpu_hal" && text.starts_with("gpu-allocator:") {
            if let Ok(mut slot) = GPU_ALLOCATOR_ERROR.lock() {
                *slot = Some(sanitize_log_text(&text).into_owned());
            }
        }
        #[cfg(target_os = "android")]
        write_android_logcat(record.level(), record.target(), &text);
        // Telemetry is studio-only; an exported game (logcat-only
        // mode) must never stream its logs anywhere.
        #[cfg(any(target_os = "android", target_os = "ios"))]
        if !LOGCAT_ONLY.load(Ordering::Relaxed) {
            crate::android_telemetry::record_log(record.level(), record.target(), &text);
        }
        if let Some(session) = SESSION.get() {
            let urgent = record.level() <= ::log::Level::Warn;
            if let Some(tx) = session.tx.as_ref() {
                let _ = tx.try_send(LogCmd::Record {
                    level: record.level(),
                    target: record.target().to_owned(),
                    text,
                    flush: urgent,
                });
            } else if let Ok(mut writer) = session.writer.lock() {
                write_record(&mut writer, record.level(), record.target(), &text);
                if urgent {
                    let _ = writer.flush();
                }
            }
        }
    }

    fn flush(&self) {
        if let Some(session) = SESSION.get() {
            if let Some(tx) = session.tx.as_ref() {
                let _ = tx.try_send(LogCmd::Flush);
            } else if let Ok(mut writer) = session.writer.lock() {
                let _ = writer.flush();
            }
        }
    }
}

#[cfg(target_os = "android")]
fn write_android_logcat(level: ::log::Level, target: &str, text: &str) {
    use android_log_sys::{__android_log_write, LogPriority};
    let prio = match level {
        ::log::Level::Error => LogPriority::ERROR,
        ::log::Level::Warn => LogPriority::WARN,
        ::log::Level::Info => LogPriority::INFO,
        ::log::Level::Debug => LogPriority::DEBUG,
        ::log::Level::Trace => LogPriority::VERBOSE,
    } as std::os::raw::c_int;
    let sanitized = sanitize_log_text(text);
    let msg = format!("{target}: {sanitized}");
    if let Ok(c_msg) = std::ffi::CString::new(msg.replace('\0', " ")) {
        // SAFETY: both pointers are valid NUL-terminated C strings.
        unsafe {
            __android_log_write(prio, c"Rustudio".as_ptr(), c_msg.as_ptr());
        }
    }
}

fn sanitize_log_text(text: &str) -> std::borrow::Cow<'_, str> {
    // Omit messages that look like they carry raw session cookies or auth headers.
    let lower = text.to_ascii_lowercase();
    if [
        "roblosecurity",
        "warning:-do-not-share",
        "authorization:",
        "cookie:",
        "x-csrf-token:",
        "bearer ",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
    {
        return std::borrow::Cow::Borrowed("[message omitted because it may contain credentials]");
    }
    let bounded = text.get(..text.floor_char_boundary(8192)).unwrap_or(text);
    if !bounded.contains("://") {
        return std::borrow::Cow::Borrowed(bounded);
    }
    // Keep URLs readable for diagnostics (e.g. rbxassetid://, https://host/path)
    // while stripping any embedded userinfo (user:pass@) and signed query/fragment.
    let mut out = String::with_capacity(bounded.len());
    let mut rest = bounded;
    while let Some(scheme_sep) = rest.find("://") {
        let after_sep = scheme_sep + 3;
        let url_end = rest[after_sep..]
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | ')' | ']' | '}'))
            .map(|i| after_sep + i)
            .unwrap_or(rest.len());
        out.push_str(&rest[..after_sep]);
        let body = &rest[after_sep..url_end];
        let (path_part, has_query) = match body.find(['?', '#']) {
            Some(q) => (&body[..q], body.as_bytes()[q] == b'?'),
            None => (body, false),
        };
        let authority_end = path_part.find('/').unwrap_or(path_part.len());
        let authority = &path_part[..authority_end];
        let clean_body = match authority.rfind('@') {
            Some(at) => {
                out.push_str("[redacted]@");
                &path_part[at + 1..]
            }
            None => path_part,
        };
        out.push_str(clean_body);
        if has_query {
            out.push_str("?[redacted]");
        }
        rest = &rest[url_end..];
    }
    out.push_str(rest);
    std::borrow::Cow::Owned(out)
}

fn write_record(writer: &mut BufWriter<File>, level: ::log::Level, target: &str, text: &str) {
    let text = sanitize_log_text(text);

    if writer
        .stream_position()
        .is_ok_and(|position| position >= MAX_BYTES)
    {
        let _ = writer.flush();
        if writer.get_mut().set_len(0).and_then(|()| writer.rewind()).is_err() {
            return;
        }
        let _ = writeln!(writer, "Diagnostic log restarted after reaching 4 MiB");
    }
    let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let _ = writeln!(writer, "{now} {level:5} {target} {:?}", text.as_ref());
}

/// The panic hook can run while the logging lock is already held.
pub(crate) fn panic_at(location: &str) {
    // Logcat even with no session file (exported standalone).
    #[cfg(target_os = "android")]
    write_android_logcat(
        ::log::Level::Error,
        "rustudio::crash",
        &format!("Panic at {location}; see crash report"),
    );
    if let Some(session) = SESSION.get() {
        if let Ok(mut writer) = session.writer.try_lock() {
            write_record(
                &mut writer,
                ::log::Level::Error,
                "rustudio::crash",
                &format!("Panic at {location}; see crash report"),
            );
            let _ = writer.flush();
        }
    }
}

/// Best-effort diagnostic line for a native crash (e.g. Windows SEH).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn fatal_note(note: &str) {
    #[cfg(target_os = "android")]
    write_android_logcat(::log::Level::Error, "rustudio::crash", note);
    if let Some(session) = SESSION.get() {
        if let Ok(mut writer) = session.writer.try_lock() {
            write_record(&mut writer, ::log::Level::Error, "rustudio::crash", note);
            let _ = writer.flush();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{record_enabled, sanitize_log_text};
    use ::log::Level;

    #[test]
    fn logcat_only_filter_keeps_errors_and_phases() {
        // Standalone, Debug logs off.
        assert!(record_enabled(Level::Error, "rustudio::gpu", true, false));
        assert!(record_enabled(Level::Warn, "wgpu_core::device", true, false));
        assert!(record_enabled(Level::Warn, "egui_wgpu::renderer", true, false));
        assert!(record_enabled(Level::Info, "rustudio::android", true, false));
        assert!(!record_enabled(Level::Info, "rustudio::play", true, false));
        assert!(!record_enabled(Level::Info, "wgpu_core", true, false));
        assert!(!record_enabled(Level::Error, "some_other_crate", true, false));
        // Standalone, Debug logs on: full Info like the studio.
        assert!(record_enabled(Level::Info, "rustudio::play", true, true));
        assert!(!record_enabled(Level::Debug, "rustudio::play", true, true));
        // Studio session mode unchanged.
        assert!(record_enabled(Level::Info, "rustudio::play", false, false));
        assert!(record_enabled(Level::Warn, "naga::front", false, false));
        assert!(!record_enabled(Level::Info, "naga::front", false, false));
    }

    #[test]
    fn gpu_allocator_failure_survives_followup_validation_errors() {
        use ::log::{Level, Log, Record};
        let failure = "gpu-allocator: Failed to map: Mapping of a memory object has failed";
        for (target, message) in [("wgpu_hal", failure), ("rustudio::gpu", "Buffer has been destroyed")] {
            super::DiagnosticLogger.log(&Record::builder()
                .level(Level::Error)
                .target(target)
                .args(format_args!("{message}"))
                .build());
        }
        assert_eq!(super::take_gpu_allocator_error().as_deref(), Some(failure));
        assert_eq!(super::take_gpu_allocator_error(), None);
    }

    #[test]
    fn redacts_secrets_but_keeps_sanitized_urls() {
        assert_eq!(
            sanitize_log_text("Cookie: .ROBLOSECURITY=secret"),
            "[message omitted because it may contain credentials]"
        );
        assert_eq!(
            sanitize_log_text("Authorization: Bearer abc123"),
            "[message omitted because it may contain credentials]"
        );
        assert_eq!(
            sanitize_log_text("failed to load rbxassetid://12345"),
            "failed to load rbxassetid://12345"
        );
        assert_eq!(
            sanitize_log_text("GET https://user:pw@cdn.example.com/asset/1?sig=secret&exp=9 failed"),
            "GET https://[redacted]@cdn.example.com/asset/1?[redacted] failed"
        );
    }
}
