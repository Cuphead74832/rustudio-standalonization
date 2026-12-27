//! Mac / Web / Android export assembly.
//!
//! The payload itself is identical on every platform (places,
//! assets and contents embedded, bytecode scripts, per-session
//! obfuscation key patched into the template's key slot); only the
//! container differs:
//!
//! - **Mac**: `<Game>.app/Contents/MacOS/<Game>` is the template
//!   Mach-O (universal when built so) with the payload frame appended
//!   as an overlay — the same append Windows/Linux use, and Mach-O
//!   loaders ignore trailing overlay bytes. `Info.plist` and
//!   `Resources/icon.icns` complete the bundle. Signing order
//!   matters: appending the payload invalidates any signature the
//!   template carried, so ad-hoc signing (`codesign`, or `rcodesign`
//!   when cross-exporting from Linux/Windows) runs *after* the
//!   append, and the payload is re-read afterwards to prove the
//!   signer did not strip the overlay; if it did, the unsigned
//!   (working) executable is restored and a warning says so.
//! - **Web**: one self-contained `.html`: the wasm player and its
//!   wasm-bindgen glue embedded base64, the payload frame embedded
//!   base64 beside them. A wasm module cannot carry an appended
//!   frame (trailing bytes fail validation), so the frame travels
//!   separately and the page hands both to the runtime as
//!   `window.__RUSTUDIO_STANDALONE_WASM__` (key slot already patched)
//!   and `window.__RUSTUDIO_STANDALONE_PAYLOAD__` (the frame); the
//!   runtime opens it with
//!   [`crate::unpack_payload_frame_with_carrier`]. Serve the file
//!   from any static webserver (or open it directly); hosting a
//!   server from it is disabled in the manifest
//!   (`play_offline_only`/`connect_greyed`).
//! - **Android**: the template APK (every ABI's native lib inside)
//!   with the payload frame injected as `assets/standalone-payload.bin`,
//!   the key slot patched in the main native lib of every ABI
//!   (helper libs like `libc++_shared.so` carry no slot), the manifest
//!   package/label rewritten to the game's, old signature files
//!   stripped, entries zipaligned on write, then signed with this
//!   computer's per-installation key via `apksigner` (see
//!   [`crate::signing`]). The runtime reads the asset and opens it
//!   against its own native lib bytes.

use crate::payload::{
    embed_payload_in_carrier_bytes, has_key_slot_marker, pack_payload, patch_payload_key_slot,
    patch_payload_key_slot_in_wasm,
};
use crate::zipfile::{read_zip, write_zip, ZipEntry};
use crate::{ExportProfile, Payload, PayloadKey};
use std::path::{Path, PathBuf};

/// Asset path of the payload frame inside an exported APK.
pub const ANDROID_PAYLOAD_ASSET: &str = "assets/standalone-payload.bin";
/// JS global holding the patched wasm bytes in a Web export.
pub const WEB_WASM_GLOBAL: &str = "__RUSTUDIO_STANDALONE_WASM__";
/// JS global holding the payload frame bytes in a Web export.
pub const WEB_PAYLOAD_GLOBAL: &str = "__RUSTUDIO_STANDALONE_PAYLOAD__";

/// Placeholder application id the Android template APK is built with
/// (`tools/standalone/build-android.sh`); export rewrites it to the
/// game's bundle id in the binary manifest.
pub const ANDROID_TEMPLATE_PACKAGE: &str = "org.rustudio.standalone.template";
/// Placeholder app label in the Android template manifest.
pub const ANDROID_TEMPLATE_LABEL: &str = "Rustudio Standalone Template";
/// The Android template's main native lib (one per ABI), the one
/// that links the standalone crate and must carry the key slot.
/// Helper libs shipped beside it (e.g. `libc++_shared.so`, copied in
/// by `tools/standalone/build-android.sh` when the main lib needs
/// it) never carry a slot and are left alone at export.
pub const ANDROID_MAIN_LIB: &str = "librustudio_android.so";

fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn base64_encode(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        out.push(TABLE[(b[0] >> 2) as usize] as char);
        out.push(TABLE[(((b[0] & 3) << 4) | (b[1] >> 4)) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(((b[1] & 15) << 2) | (b[2] >> 6)) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(b[2] & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

// ---------------------------------------------------------------- Mac

/// Wraps a PNG icon as an `.icns` container (PNG-compressed entries,
/// the format modern macOS reads). An icon that already is `.icns`
/// passes through. The same PNG is registered at the large sizes;
/// macOS scales it for smaller slots.
fn icon_to_icns(icon: &[u8]) -> Option<Vec<u8>> {
    if icon.starts_with(b"icns") {
        return Some(icon.to_vec());
    }
    if !icon.starts_with(b"\x89PNG\r\n\x1a\n") {
        return None;
    }
    // 'ic09' = 512x512 PNG, 'ic10' = 1024x1024 PNG.
    let mut out = Vec::new();
    out.extend_from_slice(b"icns");
    let total = 8 + 2 * (8 + icon.len());
    out.extend_from_slice(&(total as u32).to_be_bytes());
    for kind in [b"ic09", b"ic10"] {
        out.extend_from_slice(kind);
        out.extend_from_slice(&((8 + icon.len()) as u32).to_be_bytes());
        out.extend_from_slice(icon);
    }
    Some(out)
}

fn mac_info_plist(profile: &ExportProfile, exe_name: &str, has_icon: bool) -> String {
    let name = xml_escape(&profile.game_name);
    let icon = if has_icon {
        "\t<key>CFBundleIconFile</key>\n\t<string>icon</string>\n"
    } else {
        ""
    };
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleDevelopmentRegion</key>
	<string>en</string>
	<key>CFBundleDisplayName</key>
	<string>{name}</string>
	<key>CFBundleExecutable</key>
	<string>{exe}</string>
{icon}	<key>CFBundleIdentifier</key>
	<string>{bundle_id}</string>
	<key>CFBundleInfoDictionaryVersion</key>
	<string>6.0</string>
	<key>CFBundleName</key>
	<string>{name}</string>
	<key>CFBundlePackageType</key>
	<string>APPL</string>
	<key>CFBundleShortVersionString</key>
	<string>1.0</string>
	<key>CFBundleVersion</key>
	<string>1.0</string>
	<key>LSMinimumSystemVersion</key>
	<string>11.0</string>
	<key>NSHighResolutionCapable</key>
	<true/>
</dict>
</plist>
"#,
        exe = xml_escape(exe_name),
        bundle_id = xml_escape(&profile.effective_bundle_id()),
    )
}

fn find_on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

/// Assembles `<output_dir>/<Game>.app` from the Mac template.
/// Returns the bundle path and warnings (signing state included).
pub fn assemble_mac_app(
    template_path: &Path,
    output_dir: &Path,
    profile: &ExportProfile,
    payload: &Payload,
    key: &PayloadKey,
) -> Result<(PathBuf, Vec<String>), String> {
    let mut warnings = Vec::new();
    let template = std::fs::read(template_path)
        .map_err(|e| format!("reading template {}: {e}", template_path.display()))?;
    // Mach-O magics: thin 32/64 (both endian) and universal (fat).
    let magic = template.get(..4).unwrap_or(&[]);
    let is_macho = matches!(
        magic,
        b"\xfe\xed\xfa\xce" | b"\xfe\xed\xfa\xcf" | b"\xce\xfa\xed\xfe" | b"\xcf\xfa\xed\xfe"
            | b"\xca\xfe\xba\xbe" | b"\xbe\xba\xfe\xca"
    );
    if !is_macho {
        warnings.push(
            "Mac template does not start with a Mach-O magic; exporting anyway \
             (a real template is built by tools/standalone/build-mac.sh)"
                .to_string(),
        );
    }
    let exe_bytes = embed_payload_in_carrier_bytes(&template, payload, key)?;

    let game = if profile.game_name.trim().is_empty() {
        "Game".to_string()
    } else {
        profile.game_name.trim().to_string()
    };
    let app = output_dir.join(format!("{game}.app"));
    let macos_dir = app.join("Contents").join("MacOS");
    let resources_dir = app.join("Contents").join("Resources");
    // Replace a previous export of the same game wholesale, so stale
    // files from an older bundle never linger.
    if app.exists() {
        std::fs::remove_dir_all(&app)
            .map_err(|e| format!("removing old {}: {e}", app.display()))?;
    }
    std::fs::create_dir_all(&macos_dir)
        .map_err(|e| format!("creating {}: {e}", macos_dir.display()))?;
    std::fs::create_dir_all(&resources_dir)
        .map_err(|e| format!("creating {}: {e}", resources_dir.display()))?;

    let exe_path = macos_dir.join(&game);
    std::fs::write(&exe_path, &exe_bytes)
        .map_err(|e| format!("writing {}: {e}", exe_path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&exe_path, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("making {} executable: {e}", exe_path.display()))?;
    }

    let mut has_icon = false;
    if let Some(icon) = &payload.icon {
        match icon_to_icns(icon) {
            Some(icns) => {
                let icon_path = resources_dir.join("icon.icns");
                std::fs::write(&icon_path, icns)
                    .map_err(|e| format!("writing {}: {e}", icon_path.display()))?;
                has_icon = true;
            }
            None => warnings.push(
                "profile icon is neither PNG nor .icns; the .app ships without an icon"
                    .to_string(),
            ),
        }
    }
    let plist_path = app.join("Contents").join("Info.plist");
    std::fs::write(&plist_path, mac_info_plist(profile, &game, has_icon))
        .map_err(|e| format!("writing {}: {e}", plist_path.display()))?;

    // Sign AFTER appending the payload (appending invalidates any
    // template signature), then prove the payload survived signing.
    let signer = find_on_path("codesign")
        .map(|p| (p, true))
        .or_else(|| find_on_path("rcodesign").map(|p| (p, false)));
    match signer {
        Some((tool, is_codesign)) => {
            let mut command = std::process::Command::new(&tool);
            if is_codesign {
                command.args(["--force", "--deep", "--sign", "-"]).arg(&app);
            } else {
                command.arg("sign").arg(&app);
            }
            match command.output() {
                Ok(output) if output.status.success() => {
                    match crate::read_payload_from_exe(&exe_path) {
                        Ok(Some(_)) => {}
                        _ => {
                            // The signer stripped/rebuilt the overlay:
                            // a signed bundle without its game is
                            // useless, so restore the working unsigned
                            // executable and say so plainly.
                            let _ = std::fs::write(&exe_path, &exe_bytes);
                            #[cfg(unix)]
                            {
                                use std::os::unix::fs::PermissionsExt;
                                let _ = std::fs::set_permissions(
                                    &exe_path,
                                    std::fs::Permissions::from_mode(0o755),
                                );
                            }
                            warnings.push(format!(
                                "{} removed the appended payload while signing; \
                                 the .app was restored unsigned (right-click > Open \
                                 on first launch, or re-sign on a Mac)",
                                tool.display()
                            ));
                        }
                    }
                }
                Ok(output) => warnings.push(format!(
                    "ad-hoc signing with {} failed ({}); the .app is unsigned \
                     (right-click > Open on first launch)",
                    tool.display(),
                    String::from_utf8_lossy(&output.stderr).trim()
                )),
                Err(e) => warnings.push(format!(
                    "could not run {} ({e}); the .app is unsigned",
                    tool.display()
                )),
            }
        }
        None => warnings.push(
            "no codesign/rcodesign found; the .app is unsigned (ad-hoc signing \
             must happen after the payload append). On Apple Silicon an \
             unsigned app may be refused: sign it on a Mac with \
             `codesign --force --deep --sign - <Game>.app`, or install \
             rcodesign on this computer and re-export"
                .to_string(),
        ),
    }
    Ok((app, warnings))
}

// ---------------------------------------------------------------- Web

/// Finds `(wasm, glue_js)` bytes in a Web template: a directory
/// holding the wasm-bindgen output (`*_bg.wasm` + matching `.js`), or
/// a `.wasm` file with its glue beside it.
fn read_web_template(template_path: &Path) -> Result<(Vec<u8>, Vec<u8>), String> {
    let (wasm_path, js_path) = if template_path.is_dir() {
        let mut wasm = None;
        let mut js = None;
        let entries = std::fs::read_dir(template_path)
            .map_err(|e| format!("reading {}: {e}", template_path.display()))?;
        for entry in entries.flatten() {
            let path = entry.path();
            match path.extension().and_then(|e| e.to_str()) {
                Some("wasm") => wasm = Some(path),
                Some("js") => js = Some(path),
                _ => {}
            }
        }
        match (wasm, js) {
            (Some(w), Some(j)) => (w, j),
            _ => {
                return Err(format!(
                    "Web template folder {} must contain the wasm player (.wasm) \
                     and its wasm-bindgen glue (.js); build it with \
                     tools/standalone/build-web.sh",
                    template_path.display()
                ))
            }
        }
    } else {
        let stem = template_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .trim_end_matches(".wasm")
            .trim_end_matches("_bg")
            .to_string();
        let js = template_path.with_file_name(format!("{stem}.js"));
        if !js.is_file() {
            return Err(format!(
                "Web template {} has no wasm-bindgen glue beside it (expected {}); \
                 build it with tools/standalone/build-web.sh",
                template_path.display(),
                js.display()
            ));
        }
        (template_path.to_path_buf(), js)
    };
    let wasm = std::fs::read(&wasm_path)
        .map_err(|e| format!("reading {}: {e}", wasm_path.display()))?;
    let glue = std::fs::read(&js_path)
        .map_err(|e| format!("reading {}: {e}", js_path.display()))?;
    Ok((wasm, glue))
}

/// Assembles the single self-contained `.html` Web export. The
/// manifest inside `payload` must already carry the Web hosting
/// flags (`StandaloneManifest::new` sets them for Web profiles).
pub fn assemble_web_html(
    template_path: &Path,
    output_dir: &Path,
    profile: &ExportProfile,
    payload: &Payload,
    key: &PayloadKey,
) -> Result<(PathBuf, Vec<String>), String> {
    let (mut wasm, glue) = read_web_template(template_path)?;
    if !wasm.starts_with(b"\0asm") {
        return Err(format!(
            "Web template {} is not a wasm module",
            template_path.display()
        ));
    }
    // Patch the session key into the wasm's key slot; the frame
    // itself travels separately (see module docs). The wasm finder
    // requires the slot's sentinel tail: without it the zero shares
    // may have been trimmed from the data segment and the bytes
    // after the marker are not provably patchable.
    patch_payload_key_slot_in_wasm(&mut wasm, key)
        .map_err(|e| format!("Web template {}: {e}", template_path.display()))?;
    let frame = pack_payload(payload, Some(key))?;

    let game = if profile.game_name.trim().is_empty() {
        "Game".to_string()
    } else {
        profile.game_name.trim().to_string()
    };
    let html = format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1, user-scalable=no">
<title>{title}</title>
<style>
  html, body {{ margin: 0; padding: 0; height: 100%; background: #111; overflow: hidden; }}
  #rustudio_canvas {{ width: 100%; height: 100%; display: block; touch-action: none; }}
  #loading_overlay {{ position: fixed; inset: 0; display: flex; align-items: center;
    justify-content: center; color: #ddd; font-family: system-ui, sans-serif; }}
</style>
</head>
<body>
<canvas id="rustudio_canvas"></canvas>
<div id="loading_overlay">Loading {title}…</div>
<script type="module">
// Single-file Web standalone: wasm player + glue + game payload are
// embedded base64 below. The payload frame cannot be appended to the
// wasm module (trailing bytes fail validation), so both byte arrays
// are handed to the runtime as globals before it starts; the runtime
// opens the frame against the key slot patched into the wasm.
// Hosting is disabled for Web standalones (manifest
// play_offline_only/connect_greyed): Play is offline-only.
const WASM_B64 = "{wasm_b64}";
const GLUE_B64 = "{glue_b64}";
const PAYLOAD_B64 = "{payload_b64}";
function b64ToBytes(b64) {{
  const bin = atob(b64);
  const bytes = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
  return bytes;
}}
const wasmBytes = b64ToBytes(WASM_B64);
window.{wasm_global} = wasmBytes;
window.{payload_global} = b64ToBytes(PAYLOAD_B64);
const glueUrl = URL.createObjectURL(
  new Blob([b64ToBytes(GLUE_B64)], {{ type: "text/javascript" }}));
try {{
  const glue = await import(glueUrl);
  const init = glue.default ?? glue.init;
  if (typeof init !== "function") throw new Error("wasm glue has no init export");
  await init(wasmBytes);
}} catch (err) {{
  document.getElementById("loading_overlay").textContent =
    "Failed to start: " + err;
  throw err;
}}
</script>
</body>
</html>
"#,
        title = xml_escape(&game),
        wasm_b64 = base64_encode(&wasm),
        glue_b64 = base64_encode(&glue),
        payload_b64 = base64_encode(&frame),
        wasm_global = WEB_WASM_GLOBAL,
        payload_global = WEB_PAYLOAD_GLOBAL,
    );
    std::fs::create_dir_all(output_dir)
        .map_err(|e| format!("creating {}: {e}", output_dir.display()))?;
    let out = output_dir.join(format!("{game}.html"));
    std::fs::write(&out, html).map_err(|e| format!("writing {}: {e}", out.display()))?;
    Ok((out, Vec::new()))
}

// ------------------------------------------------------------ Android

/// How an Android export signs its APK: this computer's keystore
/// (from [`crate::ensure_android_signing_key`]) plus the `apksigner`
/// to run. `apksigner: None` resolves via [`crate::find_apksigner`].
#[derive(Debug, Clone)]
pub struct AndroidSigning {
    pub keystore_path: PathBuf,
    pub alias: String,
    pub store_password: String,
    pub apksigner: Option<PathBuf>,
}

impl From<&crate::SigningKeyInfo> for AndroidSigning {
    fn from(info: &crate::SigningKeyInfo) -> Self {
        AndroidSigning {
            keystore_path: info.keystore_path.clone(),
            alias: info.alias.clone(),
            store_password: info.store_password.clone(),
            apksigner: None,
        }
    }
}

/// Rewrites strings in a binary AndroidManifest (AXML) string pool.
/// Only exact whole-string replacements are made; returns how many
/// pool entries changed. The pool is rebuilt (UTF-8 or UTF-16 as
/// found), style data copied verbatim, chunk sizes fixed up.
fn rewrite_axml_strings(
    axml: &[u8],
    replacements: &[(&str, &str)],
) -> Result<(Vec<u8>, usize), String> {
    fn u16le(b: &[u8], at: usize) -> Result<u16, String> {
        b.get(at..at + 2)
            .map(|s| u16::from_le_bytes(s.try_into().unwrap()))
            .ok_or_else(|| "binary AndroidManifest.xml is truncated".to_string())
    }
    fn u32le(b: &[u8], at: usize) -> Result<u32, String> {
        b.get(at..at + 4)
            .map(|s| u32::from_le_bytes(s.try_into().unwrap()))
            .ok_or_else(|| "binary AndroidManifest.xml is truncated".to_string())
    }
    if axml.len() < 8 || u32le(axml, 0)? != 0x0008_0003 {
        return Err("AndroidManifest.xml in the template APK is not binary AXML".to_string());
    }
    // Walk top-level chunks to the string pool (type 0x0001).
    let mut at = 8usize;
    let (pool_at, pool_size, header_size) = loop {
        if at + 8 > axml.len() {
            return Err("binary AndroidManifest.xml has no string pool".to_string());
        }
        let kind = u16le(axml, at)?;
        let header_size = u16le(axml, at + 2)? as usize;
        let size = u32le(axml, at + 4)? as usize;
        if size < 8 || at + size > axml.len() {
            return Err("binary AndroidManifest.xml chunk sizes are corrupt".to_string());
        }
        if kind == 0x0001 {
            break (at, size, header_size);
        }
        at += size;
    };
    let pool = &axml[pool_at..pool_at + pool_size];
    let string_count = u32le(pool, 8)? as usize;
    let style_count = u32le(pool, 12)? as usize;
    let flags = u32le(pool, 16)?;
    let strings_start = u32le(pool, 20)? as usize;
    let styles_start = u32le(pool, 24)? as usize;
    let utf8 = flags & 0x100 != 0;

    let mut strings: Vec<String> = Vec::with_capacity(string_count);
    for i in 0..string_count {
        let offset = u32le(pool, header_size + i * 4)? as usize;
        let start = strings_start + offset;
        let text = if utf8 {
            // u8/u16 char count, then u8/u16 byte count, then bytes.
            let mut p = start;
            let read_len = |pool: &[u8], p: &mut usize| -> Result<usize, String> {
                let first = *pool
                    .get(*p)
                    .ok_or("binary AndroidManifest.xml string pool is truncated")?;
                *p += 1;
                if first & 0x80 != 0 {
                    let second = *pool
                        .get(*p)
                        .ok_or("binary AndroidManifest.xml string pool is truncated")?;
                    *p += 1;
                    Ok(((first & 0x7f) as usize) << 8 | second as usize)
                } else {
                    Ok(first as usize)
                }
            };
            let _chars = read_len(pool, &mut p)?;
            let byte_len = read_len(pool, &mut p)?;
            let bytes = pool
                .get(p..p + byte_len)
                .ok_or("binary AndroidManifest.xml string pool is truncated")?;
            String::from_utf8_lossy(bytes).into_owned()
        } else {
            let mut p = start;
            let first = u16le(pool, p)? as usize;
            p += 2;
            let char_len = if first & 0x8000 != 0 {
                let second = u16le(pool, p)? as usize;
                p += 2;
                ((first & 0x7fff) << 16) | second
            } else {
                first
            };
            let mut units = Vec::with_capacity(char_len);
            for _ in 0..char_len {
                units.push(u16le(pool, p)?);
                p += 2;
            }
            String::from_utf16_lossy(&units)
        };
        strings.push(text);
    }

    let mut changed = 0usize;
    for text in &mut strings {
        for (from, to) in replacements {
            if text == from {
                *text = to.to_string();
                changed += 1;
            }
        }
    }
    if changed == 0 {
        return Ok((axml.to_vec(), 0));
    }

    // Rebuild the pool with the same encoding.
    let mut offsets: Vec<u32> = Vec::with_capacity(string_count);
    let mut string_data: Vec<u8> = Vec::new();
    for text in &strings {
        offsets.push(string_data.len() as u32);
        if utf8 {
            let bytes = text.as_bytes();
            for len in [text.chars().count(), bytes.len()] {
                if len < 0x80 {
                    string_data.push(len as u8);
                } else {
                    string_data.push((0x80 | (len >> 8)) as u8);
                    string_data.push((len & 0xff) as u8);
                }
            }
            string_data.extend_from_slice(bytes);
            string_data.push(0);
        } else {
            let units: Vec<u16> = text.encode_utf16().collect();
            if units.len() < 0x8000 {
                string_data.extend_from_slice(&(units.len() as u16).to_le_bytes());
            } else {
                string_data.extend_from_slice(
                    &(0x8000u16 | (units.len() >> 16) as u16).to_le_bytes(),
                );
                string_data.extend_from_slice(&((units.len() & 0xffff) as u16).to_le_bytes());
            }
            for unit in units {
                string_data.extend_from_slice(&unit.to_le_bytes());
            }
            string_data.extend_from_slice(&0u16.to_le_bytes());
        }
    }
    while string_data.len() % 4 != 0 {
        string_data.push(0);
    }
    let style_data: &[u8] = if style_count > 0 && styles_start > 0 && styles_start < pool.len() {
        &pool[styles_start..]
    } else {
        &[]
    };
    let new_strings_start = header_size + (string_count + style_count) * 4;
    let new_styles_start = if style_count > 0 {
        new_strings_start + string_data.len()
    } else {
        0
    };
    let new_pool_size = new_strings_start + string_data.len() + style_data.len();
    let mut new_pool = Vec::with_capacity(new_pool_size);
    new_pool.extend_from_slice(&0x0001u16.to_le_bytes());
    new_pool.extend_from_slice(&(header_size as u16).to_le_bytes());
    new_pool.extend_from_slice(&(new_pool_size as u32).to_le_bytes());
    new_pool.extend_from_slice(&(string_count as u32).to_le_bytes());
    new_pool.extend_from_slice(&(style_count as u32).to_le_bytes());
    new_pool.extend_from_slice(&flags.to_le_bytes());
    new_pool.extend_from_slice(&(new_strings_start as u32).to_le_bytes());
    new_pool.extend_from_slice(&(new_styles_start as u32).to_le_bytes());
    new_pool.resize(header_size, 0);
    for offset in &offsets {
        new_pool.extend_from_slice(&offset.to_le_bytes());
    }
    // Style offsets are relative to styles_start; copy them verbatim.
    if style_count > 0 {
        let style_offsets_at = header_size + string_count * 4;
        let style_offsets = pool
            .get(style_offsets_at..style_offsets_at + style_count * 4)
            .ok_or("binary AndroidManifest.xml style offsets are truncated")?;
        new_pool.extend_from_slice(style_offsets);
    }
    new_pool.extend_from_slice(&string_data);
    new_pool.extend_from_slice(style_data);
    debug_assert_eq!(new_pool.len(), new_pool_size);

    let mut out = Vec::with_capacity(axml.len() - pool_size + new_pool_size);
    out.extend_from_slice(&axml[..pool_at]);
    out.extend_from_slice(&new_pool);
    out.extend_from_slice(&axml[pool_at + pool_size..]);
    // Fix the file size in the AXML header.
    let total = out.len() as u32;
    out[4..8].copy_from_slice(&total.to_le_bytes());
    Ok((out, changed))
}

/// Injects the payload into template APK bytes and returns the
/// unsigned, zipaligned APK ready for `apksigner`: payload asset in,
/// key slot patched in the main native lib of every ABI
/// (slotless helper libs skipped), manifest package/label
/// rewritten, launcher icons replaced when the profile has a PNG
/// icon, previous signature files stripped. Split from signing so
/// it is unit-testable without a JDK/Android SDK.
pub fn inject_apk_payload(
    template_apk: &[u8],
    profile: &ExportProfile,
    payload: &Payload,
    key: &PayloadKey,
) -> Result<(Vec<u8>, Vec<String>), String> {
    let mut warnings = Vec::new();
    let entries = read_zip(template_apk)
        .map_err(|e| format!("reading Android template APK: {e}"))?;
    let frame = pack_payload(payload, Some(key))?;
    let game = if profile.game_name.trim().is_empty() {
        "Game".to_string()
    } else {
        profile.game_name.trim().to_string()
    };
    let bundle_id = profile.effective_bundle_id();

    let mut out: Vec<ZipEntry> = Vec::with_capacity(entries.len() + 1);
    let mut libs_patched = 0usize;
    let mut manifest_seen = false;
    for mut entry in entries {
        let name = entry.name.clone();
        // Strip any previous signature: apksigner re-signs from
        // scratch, and stale META-INF entries would invalidate it.
        if name.starts_with("META-INF/")
            && (name.ends_with(".SF")
                || name.ends_with(".RSA")
                || name.ends_with(".DSA")
                || name.ends_with(".EC")
                || name.ends_with("MANIFEST.MF"))
        {
            continue;
        }
        if name == ANDROID_PAYLOAD_ASSET {
            continue; // replaced below
        }
        if name.starts_with("lib/") && name.ends_with(".so") {
            // Patch every lib that carries a slot (the main lib, one
            // per ABI). Helper libs without a marker
            // (libc++_shared.so) are skipped, but the main lib
            // missing its slot is a broken template, not a skip:
            // the runtime opens the payload against that lib.
            let is_main_lib = name.rsplit('/').next() == Some(ANDROID_MAIN_LIB);
            if is_main_lib || has_key_slot_marker(&entry.data) {
                patch_payload_key_slot(&mut entry.data, key).map_err(|e| {
                    format!("Android template native lib {name}: {e}")
                })?;
                libs_patched += 1;
            }
            entry.stored = true; // page-aligned on write
        } else if name == "AndroidManifest.xml" {
            manifest_seen = true;
            let (rewritten, changed) = rewrite_axml_strings(
                &entry.data,
                &[
                    (ANDROID_TEMPLATE_PACKAGE, bundle_id.as_str()),
                    (ANDROID_TEMPLATE_LABEL, game.as_str()),
                ],
            )?;
            if changed == 0 {
                warnings.push(
                    "Android template manifest carries neither the placeholder \
                     package nor label; the APK keeps the template's identity \
                     (rebuild the template with tools/standalone/build-android.sh)"
                        .to_string(),
                );
            }
            entry.data = rewritten;
        } else if name.starts_with("res/")
            && (name.contains("ic_launcher") && name.ends_with(".png"))
        {
            if let Some(icon) = &payload.icon {
                if icon.starts_with(b"\x89PNG\r\n\x1a\n") {
                    entry.data = icon.clone();
                }
            }
        }
        out.push(entry);
    }
    if libs_patched == 0 {
        return Err(
            "Android template APK contains no lib/<abi>/*.so native library \
             with a payload key slot; rebuild it with \
             tools/standalone/build-android.sh"
                .to_string(),
        );
    }
    if !manifest_seen {
        return Err("Android template APK has no AndroidManifest.xml".to_string());
    }
    out.push(ZipEntry {
        name: ANDROID_PAYLOAD_ASSET.to_string(),
        data: frame,
        stored: false,
        external_attrs: 0,
    });
    Ok((write_zip(&out)?, warnings))
}

/// Full Android export: inject, then sign with this computer's key.
/// Signing failure (no `apksigner`, no keystore) is a clear error and
/// leaves no unsigned APK behind — an unsigned or shared-key APK is
/// never shipped.
pub fn assemble_android_apk(
    template_path: &Path,
    output_dir: &Path,
    profile: &ExportProfile,
    payload: &Payload,
    key: &PayloadKey,
    signing: Option<&AndroidSigning>,
) -> Result<(PathBuf, Vec<String>), String> {
    let signing = signing.ok_or_else(|| {
        "Android export needs this computer's signing key, but none was \
         provided (the studio generates one on first start; see \
         tools/standalone/build-android.sh). No shared/default signing \
         key is ever used."
            .to_string()
    })?;
    let apksigner = signing
        .apksigner
        .clone()
        .or_else(crate::find_apksigner)
        .ok_or_else(|| {
            "Android export needs `apksigner` from the Android SDK build-tools \
             (set ANDROID_SDK_ROOT/ANDROID_HOME or put apksigner on PATH); \
             the APK was not written unsigned"
                .to_string()
        })?;
    if !signing.keystore_path.is_file() {
        return Err(format!(
            "Android signing keystore {} does not exist; the studio generates \
             it on first start (a JDK with keytool is required)",
            signing.keystore_path.display()
        ));
    }
    let template = std::fs::read(template_path)
        .map_err(|e| format!("reading template {}: {e}", template_path.display()))?;
    let (unsigned, warnings) = inject_apk_payload(&template, profile, payload, key)?;

    let game = if profile.game_name.trim().is_empty() {
        "Game".to_string()
    } else {
        profile.game_name.trim().to_string()
    };
    std::fs::create_dir_all(output_dir)
        .map_err(|e| format!("creating {}: {e}", output_dir.display()))?;
    let unsigned_path = output_dir.join(format!(".{game}-unsigned.apk"));
    let out_path = output_dir.join(format!("{game}.apk"));
    std::fs::write(&unsigned_path, &unsigned)
        .map_err(|e| format!("writing {}: {e}", unsigned_path.display()))?;
    let result = std::process::Command::new(&apksigner)
        .args([
            "sign",
            "--ks",
        ])
        .arg(&signing.keystore_path)
        .args([
            "--ks-key-alias",
            &signing.alias,
            "--ks-pass",
            &format!("pass:{}", signing.store_password),
            "--key-pass",
            &format!("pass:{}", signing.store_password),
            "--out",
        ])
        .arg(&out_path)
        .arg(&unsigned_path)
        .output();
    let _ = std::fs::remove_file(&unsigned_path);
    match result {
        Ok(output) if output.status.success() && out_path.is_file() => Ok((out_path, warnings)),
        Ok(output) => {
            let _ = std::fs::remove_file(&out_path);
            Err(format!(
                "apksigner failed to sign the APK: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ))
        }
        Err(e) => {
            let _ = std::fs::remove_file(&out_path);
            Err(format!("running {}: {e}", apksigner.display()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{PlaceEntry, StandaloneManifest, TargetPlatform};

    fn sample_payload(platform: TargetPlatform) -> (ExportProfile, Payload) {
        let profile = ExportProfile {
            game_name: "My Game".to_string(),
            platform,
            single_file: true,
            ..ExportProfile::default()
        };
        let entry = PlaceEntry {
            place_id: 7,
            file_name: "7.rbxl".to_string(),
        };
        let payload = Payload {
            manifest: StandaloneManifest::new(profile.clone(), vec![entry.clone()], 7),
            places: vec![(entry, b"fake rbxl".to_vec())],
            assets: vec![("999".to_string(), b"asset".to_vec())],
            contents: Vec::new(),
            icon: Some(b"\x89PNG\r\n\x1a\nfake-png".to_vec()),
        };
        (profile, payload)
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rustudio-platforms-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn mac_app_bundle_assembly() {
        let dir = temp_dir("mac");
        // Fake universal Mach-O: fat magic + two key slots (one per
        // slice) — both must be patched with the session key.
        let mut template = b"\xca\xfe\xba\xbe".to_vec();
        template.extend_from_slice(&crate::unpatched_key_slot());
        template.extend_from_slice(b"slice-two");
        template.extend_from_slice(&crate::unpatched_key_slot());
        let template_path = dir.join("mac-client");
        std::fs::write(&template_path, &template).unwrap();
        let (profile, payload) = sample_payload(TargetPlatform::Mac);
        let key = PayloadKey::from_bytes([5u8; 32]);
        let (app, warnings) =
            assemble_mac_app(&template_path, &dir, &profile, &payload, &key).unwrap();
        assert_eq!(app, dir.join("My Game.app"));
        let exe = app.join("Contents/MacOS/My Game");
        let loaded = crate::read_payload_from_exe(&exe).unwrap().unwrap();
        assert_eq!(loaded.manifest.main_place_id, 7);
        assert!(!loaded.manifest.play_offline_only);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&exe).unwrap().permissions().mode();
            assert_eq!(mode & 0o111, 0o111, "bundle executable must be +x");
        }
        let plist = std::fs::read_to_string(app.join("Contents/Info.plist")).unwrap();
        assert!(plist.contains("<string>My Game</string>"), "{plist}");
        assert!(
            plist.contains("org.rustudio.standalone.mygame"),
            "{plist}"
        );
        assert!(plist.contains("CFBundleIconFile"), "{plist}");
        let icns = std::fs::read(app.join("Contents/Resources/icon.icns")).unwrap();
        assert!(icns.starts_with(b"icns"));
        // No codesign/rcodesign in the test VM: the warning documents
        // the unsigned state instead of pretending otherwise. (If a
        // signer exists, signing a fake Mach-O fails and also warns.)
        assert!(
            warnings.iter().any(|w| w.contains("unsigned")),
            "{warnings:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn web_single_html_assembly() {
        let dir = temp_dir("web");
        let template_dir = dir.join("web-client");
        std::fs::create_dir_all(&template_dir).unwrap();
        let mut wasm = b"\0asm\x01\0\0\0".to_vec();
        wasm.extend_from_slice(&crate::payload::unpatched_key_slot_with_sentinel());
        std::fs::write(template_dir.join("player_bg.wasm"), &wasm).unwrap();
        std::fs::write(
            template_dir.join("player.js"),
            b"export default async function init() {}",
        )
        .unwrap();
        let (profile, payload) = sample_payload(TargetPlatform::Web);
        assert!(payload.manifest.play_offline_only);
        assert!(payload.manifest.connect_greyed);
        let key = PayloadKey::from_bytes([6u8; 32]);
        let (html_path, _) =
            assemble_web_html(&template_dir, &dir, &profile, &payload, &key).unwrap();
        assert_eq!(html_path, dir.join("My Game.html"));
        let html = std::fs::read_to_string(&html_path).unwrap();
        assert!(html.contains(WEB_WASM_GLOBAL));
        assert!(html.contains(WEB_PAYLOAD_GLOBAL));
        assert!(html.contains("rustudio_canvas"));
        // Exactly one file was produced beside the template folder.
        let produced: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(produced.len(), 2, "{produced:?}");
        // The embedded frame opens against the patched wasm carrier:
        // extract both base64 blobs the way the page would.
        let extract = |name: &str| -> Vec<u8> {
            let start = html.find(&format!("const {name} = \"")).unwrap()
                + format!("const {name} = \"").len();
            let end = html[start..].find('"').unwrap() + start;
            base64_decode(&html[start..end])
        };
        let patched_wasm = extract("WASM_B64");
        let frame = extract("PAYLOAD_B64");
        let loaded = crate::unpack_payload_frame_with_carrier(&patched_wasm, &frame).unwrap();
        assert_eq!(loaded.manifest.main_place_id, 7);
        assert!(loaded.manifest.play_offline_only && loaded.manifest.connect_greyed);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn web_template_without_patchable_slot_fails() {
        // The shipped-template failure this guards: a wasm whose
        // entry point never anchored the standalone crate has no
        // slot at all, and a pre-sentinel slot's shares are not
        // provably patchable. Both must fail the export with a
        // rebuild message, never produce an unobfuscated .html.
        for (tag, slot) in [
            ("web-noslot", Vec::new()),
            ("web-nosentinel", crate::unpatched_key_slot().to_vec()),
        ] {
            let dir = temp_dir(tag);
            let template_dir = dir.join("web-client");
            std::fs::create_dir_all(&template_dir).unwrap();
            let mut wasm = b"\0asm\x01\0\0\0".to_vec();
            wasm.extend_from_slice(&slot);
            wasm.extend_from_slice(b"section-bytes");
            std::fs::write(template_dir.join("player_bg.wasm"), &wasm).unwrap();
            std::fs::write(template_dir.join("player.js"), b"export default 1").unwrap();
            let (profile, payload) = sample_payload(TargetPlatform::Web);
            let key = PayloadKey::from_bytes([6u8; 32]);
            let err = assemble_web_html(&template_dir, &dir, &profile, &payload, &key)
                .unwrap_err();
            assert!(err.contains("rebuild"), "{tag}: {err}");
            assert!(!dir.join("My Game.html").exists(), "{tag}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    fn base64_decode(text: &str) -> Vec<u8> {
        let mut table = [255u8; 256];
        for (i, c) in b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"
            .iter()
            .enumerate()
        {
            table[*c as usize] = i as u8;
        }
        let mut out = Vec::new();
        let bytes: Vec<u8> = text.bytes().filter(|b| *b != b'=').collect();
        for chunk in bytes.chunks(4) {
            let v: Vec<u32> = chunk.iter().map(|b| u32::from(table[*b as usize])).collect();
            let n = (v[0] << 18)
                | (v[1] << 12)
                | (v.get(2).copied().unwrap_or(0) << 6)
                | v.get(3).copied().unwrap_or(0);
            out.push((n >> 16) as u8);
            if chunk.len() > 2 {
                out.push((n >> 8) as u8);
            }
            if chunk.len() > 3 {
                out.push(n as u8);
            }
        }
        out
    }

    /// Minimal binary AXML: header + UTF-8 string pool with the
    /// template placeholders, enough to exercise the rewrite.
    fn fake_axml() -> Vec<u8> {
        let strings = [
            ANDROID_TEMPLATE_PACKAGE,
            ANDROID_TEMPLATE_LABEL,
            "android.intent.action.MAIN",
        ];
        let mut offsets = Vec::new();
        let mut data = Vec::new();
        for s in strings {
            offsets.push(data.len() as u32);
            data.push(s.chars().count() as u8);
            data.push(s.len() as u8);
            data.extend_from_slice(s.as_bytes());
            data.push(0);
        }
        while data.len() % 4 != 0 {
            data.push(0);
        }
        let header_size = 28usize;
        let strings_start = header_size + strings.len() * 4;
        let pool_size = strings_start + data.len();
        let mut pool = Vec::new();
        pool.extend_from_slice(&0x0001u16.to_le_bytes());
        pool.extend_from_slice(&(header_size as u16).to_le_bytes());
        pool.extend_from_slice(&(pool_size as u32).to_le_bytes());
        pool.extend_from_slice(&(strings.len() as u32).to_le_bytes());
        pool.extend_from_slice(&0u32.to_le_bytes()); // styles
        pool.extend_from_slice(&0x100u32.to_le_bytes()); // UTF-8 flag
        pool.extend_from_slice(&(strings_start as u32).to_le_bytes());
        pool.extend_from_slice(&0u32.to_le_bytes()); // styles start
        for offset in offsets {
            pool.extend_from_slice(&offset.to_le_bytes());
        }
        pool.extend_from_slice(&data);
        let mut axml = Vec::new();
        axml.extend_from_slice(&0x0008_0003u32.to_le_bytes());
        axml.extend_from_slice(&((8 + pool.len()) as u32).to_le_bytes());
        axml.extend_from_slice(&pool);
        axml
    }

    fn fake_template_apk() -> Vec<u8> {
        let lib = |abi: &str| {
            let mut data = format!("ELF-{abi}").into_bytes();
            data.extend_from_slice(&crate::unpatched_key_slot());
            ZipEntry {
                name: format!("lib/{abi}/{ANDROID_MAIN_LIB}"),
                data,
                stored: true,
                external_attrs: 0,
            }
        };
        write_zip(&[
            ZipEntry {
                name: "AndroidManifest.xml".into(),
                data: fake_axml(),
                stored: false,
                external_attrs: 0,
            },
            lib("arm64-v8a"),
            lib("armeabi-v7a"),
            lib("x86_64"),
            lib("x86"),
            // Helper lib with no key slot, as build-android.sh
            // copies in beside the main lib: must be skipped, not
            // fail the export.
            ZipEntry {
                name: "lib/arm64-v8a/libc++_shared.so".into(),
                data: b"ELF-helper-no-slot".to_vec(),
                stored: true,
                external_attrs: 0,
            },
            ZipEntry {
                name: "res/mipmap-xxxhdpi-v4/ic_launcher.png".into(),
                data: b"\x89PNG\r\n\x1a\nold-icon".to_vec(),
                stored: true,
                external_attrs: 0,
            },
            ZipEntry {
                name: "META-INF/CERT.SF".into(),
                data: b"old signature".to_vec(),
                stored: false,
                external_attrs: 0,
            },
            ZipEntry {
                name: "classes.dex".into(),
                data: b"dex".to_vec(),
                stored: false,
                external_attrs: 0,
            },
        ])
        .unwrap()
    }

    #[test]
    fn apk_injection() {
        let (profile, payload) = sample_payload(TargetPlatform::Android);
        let key = PayloadKey::from_bytes([7u8; 32]);
        let (apk, warnings) =
            inject_apk_payload(&fake_template_apk(), &profile, &payload, &key).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        let entries = read_zip(&apk).unwrap();
        let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        assert!(names.contains(&ANDROID_PAYLOAD_ASSET), "{names:?}");
        assert!(!names.iter().any(|n| n.starts_with("META-INF/")), "{names:?}");
        // All four ABIs present and patched; the frame opens against
        // any of them.
        let frame = &entries
            .iter()
            .find(|e| e.name == ANDROID_PAYLOAD_ASSET)
            .unwrap()
            .data;
        for abi in ["arm64-v8a", "armeabi-v7a", "x86_64", "x86"] {
            let lib = entries
                .iter()
                .find(|e| e.name == format!("lib/{abi}/{ANDROID_MAIN_LIB}"))
                .unwrap_or_else(|| panic!("missing {abi} lib"));
            let loaded = crate::unpack_payload_frame_with_carrier(&lib.data, frame).unwrap();
            assert_eq!(loaded.manifest.main_place_id, 7);
        }
        // The slotless helper lib passes through byte-identical.
        let helper = entries
            .iter()
            .find(|e| e.name == "lib/arm64-v8a/libc++_shared.so")
            .unwrap();
        assert_eq!(helper.data, b"ELF-helper-no-slot");
        // Manifest identity rewritten, other strings untouched.
        let manifest = &entries
            .iter()
            .find(|e| e.name == "AndroidManifest.xml")
            .unwrap()
            .data;
        let text = String::from_utf8_lossy(manifest);
        assert!(text.contains("org.rustudio.standalone.mygame"), "{text}");
        assert!(text.contains("My Game"), "{text}");
        assert!(!text.contains(ANDROID_TEMPLATE_PACKAGE), "{text}");
        assert!(text.contains("android.intent.action.MAIN"), "{text}");
        // Launcher icon replaced with the profile icon.
        let icon = &entries
            .iter()
            .find(|e| e.name.contains("ic_launcher"))
            .unwrap()
            .data;
        assert_eq!(icon, &payload.icon.clone().unwrap());
    }

    #[test]
    fn apk_main_lib_without_slot_fails() {
        // Helper libs are skipped, but the main lib carrying no
        // slot (dead-code-eliminated, like the Web template was)
        // must fail loudly instead of shipping an unopenable APK.
        let apk = write_zip(&[
            ZipEntry {
                name: "AndroidManifest.xml".into(),
                data: fake_axml(),
                stored: false,
                external_attrs: 0,
            },
            ZipEntry {
                name: format!("lib/arm64-v8a/{ANDROID_MAIN_LIB}"),
                data: b"ELF-main-no-slot".to_vec(),
                stored: true,
                external_attrs: 0,
            },
            ZipEntry {
                name: "lib/arm64-v8a/libc++_shared.so".into(),
                data: b"ELF-helper-no-slot".to_vec(),
                stored: true,
                external_attrs: 0,
            },
        ])
        .unwrap();
        let (profile, payload) = sample_payload(TargetPlatform::Android);
        let key = PayloadKey::from_bytes([7u8; 32]);
        let err = inject_apk_payload(&apk, &profile, &payload, &key).unwrap_err();
        assert!(err.contains(ANDROID_MAIN_LIB), "{err}");
        assert!(err.contains("no payload key slot"), "{err}");
    }

    #[test]
    fn android_export_signs_or_fails_clearly() {
        let dir = temp_dir("android");
        let template = dir.join("android-client.apk");
        std::fs::write(&template, fake_template_apk()).unwrap();
        let (profile, payload) = sample_payload(TargetPlatform::Android);
        let key = PayloadKey::from_bytes([7u8; 32]);

        // No signing key: clear error, no APK written.
        let err = assemble_android_apk(&template, &dir, &profile, &payload, &key, None)
            .unwrap_err();
        assert!(err.contains("signing key"), "{err}");
        assert!(!dir.join("My Game.apk").exists());

        // Fake apksigner (copies --out target from the unsigned input)
        // proves the pipeline wiring without a JDK/Android SDK.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let fake = dir.join("apksigner");
            std::fs::write(
                &fake,
                "#!/bin/sh\nout=\"\"; last=\"\"\nfor a in \"$@\"; do if [ \"$prev\" = \"--out\" ]; then out=\"$a\"; fi; prev=\"$a\"; last=\"$a\"; done\ncp \"$last\" \"$out\"\n",
            )
            .unwrap();
            std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
            let keystore = dir.join("ks.keystore");
            std::fs::write(&keystore, b"fake").unwrap();
            let signing = AndroidSigning {
                keystore_path: keystore,
                alias: "standalone-test".into(),
                store_password: "pw".into(),
                apksigner: Some(fake),
            };
            let (apk, _) = assemble_android_apk(
                &template,
                &dir,
                &profile,
                &payload,
                &key,
                Some(&signing),
            )
            .unwrap();
            assert_eq!(apk, dir.join("My Game.apk"));
            let entries = read_zip(&std::fs::read(&apk).unwrap()).unwrap();
            assert!(entries.iter().any(|e| e.name == ANDROID_PAYLOAD_ASSET));
            // The unsigned intermediate is cleaned up.
            assert!(!dir.join(".My Game-unsigned.apk").exists());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
