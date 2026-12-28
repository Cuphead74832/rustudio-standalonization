//! Headless standalone exporter (same engine as the studio Export window).
//! Usage: standalone-export --place <id>=<path.rbxl> [--place ...]
//!   --template <player-binary> --out <dir> [--project <offline-project-dir>]
//!   [--contents <dir>] [--game-name <name>] [--creator <name>]
//!   [--game-id <n>] [--platform windows|linux]
//!   [--kind client|server] [--single-file] [--no-multiplayer] [--icon <png>]
//!   [--platform windows|linux|mac|android] [--bundle-id <id>]
//!
//! Mac/Android are Client-only and always single-file (.app /
//! signed .apk). Android signing uses this computer's
//! per-installation key (generated on first use, renewed inside its
//! last year; a JDK with keytool plus Android SDK apksigner are
//! required — there is no shared/default key).
//!
//! Places are always embedded, scripts always compiled to bytecode and
//! the payload always obfuscated. The old `--no-embed` / `--no-bytecode`
//! / `--no-obfuscate` flags are accepted for script compatibility but
//! ignored with a warning.

use std::path::PathBuf;
use rustudio_standalone::{
    ensure_android_signing_key, export_standalone, standalone_signing_dir, AndroidSigning,
    ExportProfile, ExportRequest, PayloadKey, TargetPlatform, TemplateKind,
};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut profile = ExportProfile::default();
    let mut places: Vec<(u64, PathBuf)> = Vec::new();
    let mut template = PathBuf::new();
    let mut out = PathBuf::from("standalone-out");
    let mut project: Option<PathBuf> = None;
    let mut contents: Option<PathBuf> = None;
    let mut i = 0;
    let next = |args: &Vec<String>, i: &mut usize| -> String {
        *i += 1;
        args.get(*i).cloned().unwrap_or_default()
    };
    while i < args.len() {
        match args[i].as_str() {
            "--place" => {
                let v = next(&args, &mut i);
                if let Some((id, path)) = v.split_once('=') {
                    places.push((id.parse().unwrap_or(1), PathBuf::from(path)));
                }
            }
            "--template" => template = PathBuf::from(next(&args, &mut i)),
            "--out" => out = PathBuf::from(next(&args, &mut i)),
            "--project" => project = Some(PathBuf::from(next(&args, &mut i))),
            "--contents" => contents = Some(PathBuf::from(next(&args, &mut i))),
            "--game-name" => profile.game_name = next(&args, &mut i),
            "--creator" => profile.creator = next(&args, &mut i),
            "--game-id" => profile.game_id = next(&args, &mut i).parse().unwrap_or(0),
            // Removed override: main scene comes from the offline
            // project. Accepted for old scripts, ignored.
            "--main-place-id" => {
                let _ = next(&args, &mut i);
                eprintln!(
                    "warning: --main-place-id is ignored; the main scene \
                     comes from the offline project"
                );
            }
            "--platform" => {
                let value = next(&args, &mut i);
                match TargetPlatform::from_label(&value) {
                    Some(platform) => profile.platform = platform,
                    None => {
                        eprintln!(
                            "unknown platform {value} (windows|linux|mac|android); \
                             the Web platform was removed"
                        );
                        std::process::exit(2);
                    }
                }
            }
            "--bundle-id" => profile.bundle_id = next(&args, &mut i),
            "--kind" => {
                profile.template = if next(&args, &mut i) == "server" {
                    TemplateKind::Server
                } else {
                    TemplateKind::Client
                }
            }
            "--single-file" => profile.single_file = true,
            "--icon" => profile.icon_path = Some(PathBuf::from(next(&args, &mut i))),
            "--no-multiplayer" => profile.allow_multiplayer = false,
            "--debug-logs" => profile.debug_logs = true,
            // Removed opt-outs: accepted so old scripts keep working,
            // but ignored — embedding, bytecode and obfuscation are
            // mandatory.
            "--no-embed" | "--no-bytecode" | "--no-obfuscate" => {
                eprintln!(
                    "warning: {} is ignored; places are always embedded, scripts \
                     always compiled to bytecode and the payload always obfuscated",
                    args[i]
                );
            }
            other => eprintln!("unknown arg: {other}"),
        }
        i += 1;
    }
    if profile.game_name.is_empty() {
        profile.game_name = "Standalone Game".into();
    }
    // Extra places beyond the first ride along through a temp project dir
    // scan when --project is given; otherwise pack the first as current
    // and the rest via extra_asset_dirs is wrong, so require project for
    // multi-place CLI exports.
    if places.len() > 1 && project.is_none() {
        eprintln!("warning: multiple --place without --project packs only the first");
    }
    // Android: ensure this computer's signing key (generates/renews
    // as needed) before exporting; failure is fatal and clear.
    let android_signing = if profile.platform == TargetPlatform::Android {
        let Some(dir) = standalone_signing_dir() else {
            eprintln!("export failed: no studio data directory for the signing key");
            std::process::exit(1);
        };
        match ensure_android_signing_key(&dir) {
            Ok(info) => Some(AndroidSigning::from(&info)),
            Err(e) => {
                eprintln!("export failed: {e}");
                std::process::exit(1);
            }
        }
    } else {
        None
    };
    let req = ExportRequest {
        profile,
        project_root: project,
        current_place: places.into_iter().next(),
        template_path: template,
        output_dir: out,
        contents_dir: contents,
        extra_asset_dirs: Vec::new(),
        // One fresh random payload key per CLI invocation.
        session_key: Some(PayloadKey::generate()),
        android_signing,
    };
    match export_standalone(&req) {
        Ok(report) => {
            println!(
                "exported {} ({} place(s), {} asset(s), single_file={})",
                report.exe_path.display(),
                report.places_packed,
                report.assets_packed,
                report.single_file
            );
            for w in &report.warnings {
                println!("warning: {w}");
            }
        }
        Err(e) => {
            eprintln!("export failed: {e}");
            std::process::exit(1);
        }
    }
}
