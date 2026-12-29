//! Mac / Android export assembly.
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
//! - **Android**: the template APK (every ABI's native lib inside)
//!   with the payload frame injected as `assets/standalone-payload.bin`,
//!   the game's contents copied in under `assets/contents/` and its
//!   assets under `assets/contents/gameasseting/` — all of that only
//!   at export time; the template APK itself carries no payload, no
//!   game contents and no game assets. The key slot is patched in
//!   the main native lib of every ABI (helper libs like
//!   `libc++_shared.so` carry no slot), the manifest package/label
//!   rewritten to the game's, `android:debuggable` set from the
//!   profile's Debug logs choice (off/default: false, run-as
//!   denied; on: true, for testing), old signature files stripped,
//!   entries zipaligned on write, then signed with this computer's
//!   per-installation key via `apksigner` (see [`crate::signing`]).
//!   The runtime reads the payload asset, opens it with the key slot
//!   in its own native lib, and serves the contents/gameasseting
//!   entries from the APK asset manager through memory.

use crate::payload::{
    embed_payload_in_carrier_bytes, has_key_slot_marker, pack_payload, patch_payload_key_slot,
};
use crate::zipfile::{read_zip, write_zip, ZipEntry};
use crate::{ExportProfile, Payload, PayloadKey};
use std::path::{Path, PathBuf};

/// Asset path of the payload frame inside an exported APK.
pub const ANDROID_PAYLOAD_ASSET: &str = "assets/standalone-payload.bin";
/// APK entry prefix the exporter copies the game's contents under,
/// at export time only (the template APK has no such entries).
pub const ANDROID_CONTENTS_PREFIX: &str = "assets/contents/";
/// APK entry prefix the exporter copies the game's assets under,
/// at export time only, mirroring the folder export's
/// `contents/gameasseting/` layout inside the APK.
pub const ANDROID_GAMEASSETING_PREFIX: &str = "assets/contents/gameasseting/";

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
             (a real template is built by bash tools/standalone/build-mac.sh)"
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

fn axml_u16le(b: &[u8], at: usize) -> Result<u16, String> {
    b.get(at..at + 2)
        .map(|s| u16::from_le_bytes(s.try_into().unwrap()))
        .ok_or_else(|| "binary AndroidManifest.xml is truncated".to_string())
}

fn axml_u32le(b: &[u8], at: usize) -> Result<u32, String> {
    b.get(at..at + 4)
        .map(|s| u32::from_le_bytes(s.try_into().unwrap()))
        .ok_or_else(|| "binary AndroidManifest.xml is truncated".to_string())
}

/// Top-level AXML chunks as `(offset, type, header_size, size)`.
/// Every chunk size is validated against the file length, so a
/// corrupt manifest fails here instead of being patched (or, worse,
/// shipped with an unknown `android:debuggable` state).
fn axml_chunks(axml: &[u8]) -> Result<Vec<(usize, u16, usize, usize)>, String> {
    if axml.len() < 8 || axml_u32le(axml, 0)? != 0x0008_0003 {
        return Err("AndroidManifest.xml in the template APK is not binary AXML".to_string());
    }
    let mut chunks = Vec::new();
    let mut at = 8usize;
    while at < axml.len() {
        if at + 8 > axml.len() {
            return Err("binary AndroidManifest.xml chunk sizes are corrupt".to_string());
        }
        let kind = axml_u16le(axml, at)?;
        let header_size = axml_u16le(axml, at + 2)? as usize;
        let size = axml_u32le(axml, at + 4)? as usize;
        if size < 8 || header_size > size || at + size > axml.len() {
            return Err("binary AndroidManifest.xml chunk sizes are corrupt".to_string());
        }
        chunks.push((at, kind, header_size, size));
        at += size;
    }
    Ok(chunks)
}

/// The decoded string pool (chunk type 0x0001) plus the pool chunk
/// geometry [`rewrite_axml_strings`] needs to rebuild it.
struct AxmlStringPool {
    at: usize,
    size: usize,
    header_size: usize,
    style_count: usize,
    flags: u32,
    styles_start: usize,
    strings: Vec<String>,
}

fn parse_axml_string_pool(axml: &[u8]) -> Result<AxmlStringPool, String> {
    let (pool_at, _, header_size, pool_size) = axml_chunks(axml)?
        .into_iter()
        .find(|(_, kind, _, _)| *kind == 0x0001)
        .ok_or_else(|| "binary AndroidManifest.xml has no string pool".to_string())?;
    let pool = &axml[pool_at..pool_at + pool_size];
    let string_count = axml_u32le(pool, 8)? as usize;
    let style_count = axml_u32le(pool, 12)? as usize;
    let flags = axml_u32le(pool, 16)?;
    let strings_start = axml_u32le(pool, 20)? as usize;
    let styles_start = axml_u32le(pool, 24)? as usize;
    let utf8 = flags & 0x100 != 0;

    let mut strings: Vec<String> = Vec::with_capacity(string_count);
    for i in 0..string_count {
        let offset = axml_u32le(pool, header_size + i * 4)? as usize;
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
            let first = axml_u16le(pool, p)? as usize;
            p += 2;
            let char_len = if first & 0x8000 != 0 {
                let second = axml_u16le(pool, p)? as usize;
                p += 2;
                ((first & 0x7fff) << 16) | second
            } else {
                first
            };
            let mut units = Vec::with_capacity(char_len);
            for _ in 0..char_len {
                units.push(axml_u16le(pool, p)?);
                p += 2;
            }
            String::from_utf16_lossy(&units)
        };
        strings.push(text);
    }
    Ok(AxmlStringPool {
        at: pool_at,
        size: pool_size,
        header_size,
        style_count,
        flags,
        styles_start,
        strings,
    })
}

/// Rewrites strings in a binary AndroidManifest (AXML) string pool.
/// Only exact whole-string replacements are made; returns how many
/// pool entries changed. The pool is rebuilt (UTF-8 or UTF-16 as
/// found), style data copied verbatim, chunk sizes fixed up.
fn rewrite_axml_strings(
    axml: &[u8],
    replacements: &[(&str, &str)],
) -> Result<(Vec<u8>, usize), String> {
    let parsed = parse_axml_string_pool(axml)?;
    let (pool_at, pool_size, header_size) = (parsed.at, parsed.size, parsed.header_size);
    let pool = &axml[pool_at..pool_at + pool_size];
    let string_count = parsed.strings.len();
    let style_count = parsed.style_count;
    let flags = parsed.flags;
    let styles_start = parsed.styles_start;
    let utf8 = flags & 0x100 != 0;
    let mut strings = parsed.strings;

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

/// Resource id of `android:debuggable` (`android.R.attr.debuggable`).
const ANDROID_ATTR_DEBUGGABLE: u32 = 0x0101_000f;
/// The `android:` namespace URI as it appears in the string pool.
const ANDROID_NAMESPACE: &str = "http://schemas.android.com/apk/res/android";

/// Sets `android:debuggable` on the `<application>` element of a
/// binary AndroidManifest to the export profile's Debug logs choice:
/// off (the default) ships `debuggable=false`, so `run-as` and other
/// debugger access to the app's private data are denied; on ships
/// `debuggable=true` so the exporter can inspect the app while
/// testing. The template manifest carries an explicit
/// `android:debuggable="false"` (`tools/android/AndroidManifest.xml`)
/// precisely so this attribute exists in the binary AXML to flip:
/// only the attribute's typed boolean value is rewritten in place,
/// nothing is inserted or resized.
///
/// The attribute is found on the `application` start-element chunk
/// (type 0x0102) by resource id (resource-map chunk 0x0180 entry
/// 0x0101000f for its name string) and/or by name (`debuggable` in
/// the android namespace), whichever the template provides. A raw
/// string value, when present, is repointed at the matching
/// `"true"`/`"false"` pool string, or cleared when the pool has no
/// such string, so it can never disagree with the typed value.
///
/// An old template whose manifest has no such attribute defaults to
/// not debuggable on Android: that is exactly right when Debug logs
/// is off, so the manifest passes through unchanged, but when Debug
/// logs is on it is a clear export error telling the user to rebuild
/// the template — never a silently non-debuggable APK. A manifest
/// too corrupt to parse is an error either way, so an unknown
/// debuggable state is never shipped.
fn set_axml_debuggable(axml: &[u8], debuggable: bool) -> Result<Vec<u8>, String> {
    let strings = parse_axml_string_pool(axml)?.strings;
    let string_at = |index: u32| strings.get(index as usize).map(String::as_str);
    // Resource map: one resource id per string-pool index (0 = none).
    let mut resource_ids: Vec<u32> = Vec::new();
    let chunks = axml_chunks(axml)?;
    for &(at, kind, _, size) in &chunks {
        if kind == 0x0180 {
            for i in 0..(size - 8) / 4 {
                resource_ids.push(axml_u32le(axml, at + 8 + i * 4)?);
            }
        }
    }
    let raw_index = strings
        .iter()
        .position(|s| s == if debuggable { "true" } else { "false" })
        .map(|i| i as u32)
        .unwrap_or(0xffff_ffff);

    let mut out = axml.to_vec();
    let mut patched = 0usize;
    for &(at, kind, _, size) in &chunks {
        if kind != 0x0102 {
            continue; // not a start-element chunk
        }
        // ResXMLTree_node (16 bytes) + ResXMLTree_attrExt: namespace
        // and name string indices, then attribute geometry.
        if size < 36 {
            return Err("binary AndroidManifest.xml start-element chunk is truncated".to_string());
        }
        if string_at(axml_u32le(axml, at + 20)?) != Some("application") {
            continue;
        }
        let attribute_start = axml_u16le(axml, at + 24)? as usize;
        let attribute_size = axml_u16le(axml, at + 26)? as usize;
        let attribute_count = axml_u16le(axml, at + 28)? as usize;
        if attribute_size < 20 {
            return Err("binary AndroidManifest.xml attribute size is corrupt".to_string());
        }
        // attributeStart is relative to the attrExt (chunk + 16).
        let attributes_at = at + 16 + attribute_start;
        if attributes_at + attribute_count * attribute_size > at + size {
            return Err("binary AndroidManifest.xml attributes are truncated".to_string());
        }
        for i in 0..attribute_count {
            let attr = attributes_at + i * attribute_size;
            let namespace = axml_u32le(axml, attr)?;
            let name = axml_u32le(axml, attr + 4)?;
            let by_resource_id =
                resource_ids.get(name as usize).copied() == Some(ANDROID_ATTR_DEBUGGABLE);
            let by_name = string_at(name) == Some("debuggable")
                && (namespace == 0xffff_ffff
                    || string_at(namespace) == Some(ANDROID_NAMESPACE));
            if !by_resource_id && !by_name {
                continue;
            }
            // ResXMLTree_attribute: namespace, name, rawValue, then
            // the typed Res_value (size, res0, dataType, data).
            // Boolean is dataType 0x12, data 0xffffffff/0.
            if axml_u32le(axml, attr + 8)? != 0xffff_ffff {
                out[attr + 8..attr + 12].copy_from_slice(&raw_index.to_le_bytes());
            }
            out[attr + 12..attr + 14].copy_from_slice(&8u16.to_le_bytes());
            out[attr + 14] = 0;
            out[attr + 15] = 0x12;
            let data: u32 = if debuggable { 0xffff_ffff } else { 0 };
            out[attr + 16..attr + 20].copy_from_slice(&data.to_le_bytes());
            patched += 1;
        }
    }
    if patched == 0 && debuggable {
        return Err(
            "Android export: Debug logs is on, but the Android template \
             manifest has no android:debuggable attribute to turn on, so \
             the exported APK would not be debuggable (run-as would be \
             denied) despite the profile asking for it. Rebuild the \
             Android template with bash tools/standalone/build-android.sh \
             (its manifest carries android:debuggable=\"false\" for the \
             exporter to flip), then re-export. No APK was written."
                .to_string(),
        );
    }
    // patched == 0 with debuggable off: an absent attribute already
    // means not debuggable, so the manifest is correct as-is.
    Ok(out)
}

/// Validates one contents/gameasseting relative path for an APK
/// asset entry: `/`-separated, no empty, `.` or `..` segments, no
/// backslashes or drive-style colons. Returns the path unchanged.
fn apk_relative_path(kind: &str, rel: &str) -> Result<String, String> {
    if rel.is_empty()
        || rel.starts_with('/')
        || rel.contains('\\')
        || rel.contains(':')
        || rel.split('/').any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        return Err(format!("Android export: {kind} path {rel:?} is not a safe relative path"));
    }
    Ok(rel.to_string())
}

/// Injects the payload into template APK bytes and returns the
/// unsigned, zipaligned APK ready for `apksigner`: payload asset in,
/// the game's contents copied under `assets/contents/` and its
/// assets under `assets/contents/gameasseting/` (export time only —
/// any such entries already in the template are stripped, so a
/// template can never smuggle a previous game's files into an
/// export), key slot patched in the main native lib of every ABI
/// (slotless helper libs skipped), manifest package/label
/// rewritten, launcher icons replaced when the profile has a PNG
/// icon, previous signature files stripped. The payload frame
/// itself carries places/manifest/icon only; contents and assets
/// travel as APK entries listed in the manifest
/// (`apk_contents`/`apk_gameasseting`) for the runtime to read
/// through the asset manager. Split from signing so it is
/// unit-testable without a JDK/Android SDK.
pub fn inject_apk_payload(
    template_apk: &[u8],
    profile: &ExportProfile,
    payload: &Payload,
    key: &PayloadKey,
) -> Result<(Vec<u8>, Vec<String>), String> {
    let mut warnings = Vec::new();
    let entries = read_zip(template_apk)
        .map_err(|e| format!("reading Android template APK: {e}"))?;
    // Contents and game assets are copied into the APK as entries
    // below, not embedded in the payload frame: the frame manifest
    // lists them so the runtime reads exactly what was exported.
    // A contents entry already under gameasseting/ that a game
    // asset also claims loses to the asset, mirroring the folder
    // export where gameasseting is written after contents.
    let mut gameasseting: Vec<(String, Vec<u8>)> = Vec::new();
    for (rel, bytes) in &payload.assets {
        let rel = apk_relative_path("game asset", rel)?;
        if gameasseting.iter().any(|(seen, _)| seen == &rel) {
            return Err(format!("Android export: duplicate game asset path {rel:?}"));
        }
        gameasseting.push((rel, bytes.clone()));
    }
    let mut contents: Vec<(String, Vec<u8>)> = Vec::new();
    for (rel, bytes) in &payload.contents {
        let rel = apk_relative_path("contents", rel)?;
        if let Some(asset_rel) = rel.strip_prefix("gameasseting/") {
            if gameasseting.iter().any(|(seen, _)| seen == asset_rel) {
                continue;
            }
        }
        if contents.iter().any(|(seen, _)| seen == &rel) {
            return Err(format!("Android export: duplicate contents path {rel:?}"));
        }
        contents.push((rel, bytes.clone()));
    }
    let mut frame_payload = payload.clone();
    frame_payload.manifest.apk_contents =
        contents.iter().map(|(rel, _)| rel.clone()).collect();
    frame_payload.manifest.apk_gameasseting =
        gameasseting.iter().map(|(rel, _)| rel.clone()).collect();
    frame_payload.assets = Vec::new();
    frame_payload.contents = Vec::new();
    let frame = pack_payload(&frame_payload, Some(key))?;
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
        if name == ANDROID_PAYLOAD_ASSET || name.starts_with(ANDROID_CONTENTS_PREFIX) {
            // Replaced below from this export's payload. The
            // template is built with none of these; stripping them
            // here means even a stale or reused template cannot
            // carry a previous game's contents into this export.
            continue;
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
            // The documents-provider authority must be unique per
            // app or Android refuses to install a second exported
            // game (or the studio) beside this one.
            let documents_authority = format!("{bundle_id}.documents");
            let (rewritten, changed) = rewrite_axml_strings(
                &entry.data,
                &[
                    (ANDROID_TEMPLATE_PACKAGE, bundle_id.as_str()),
                    (ANDROID_TEMPLATE_LABEL, game.as_str()),
                    (
                        "io.github.rippelz.rustudio.documents",
                        documents_authority.as_str(),
                    ),
                ],
            )?;
            if changed == 0 {
                warnings.push(
                    "Android template manifest carries neither the placeholder \
                     package nor label; the APK keeps the template's identity \
                     (rebuild the template with bash tools/standalone/build-android.sh)"
                        .to_string(),
                );
            }
            // Debug logs is the one profile choice that opens the
            // app up: on makes the APK debuggable (run-as works for
            // testing), off/default keeps debuggable=false. An old
            // template without the attribute errors when on instead
            // of silently shipping non-debuggable.
            entry.data = set_axml_debuggable(&rewritten, profile.debug_logs)?;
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
             bash tools/standalone/build-android.sh"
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
    for (rel, bytes) in contents {
        out.push(ZipEntry {
            name: format!("{ANDROID_CONTENTS_PREFIX}{rel}"),
            data: bytes,
            stored: false,
            external_attrs: 0,
        });
    }
    for (rel, bytes) in gameasseting {
        out.push(ZipEntry {
            name: format!("{ANDROID_GAMEASSETING_PREFIX}{rel}"),
            data: bytes,
            stored: false,
            external_attrs: 0,
        });
    }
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
            contents: vec![
                ("content/textures/a.txt".to_string(), b"tex".to_vec()),
                // Claimed by the game asset above: the asset wins.
                ("gameasseting/999".to_string(), b"stale".to_vec()),
            ],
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

    /// Minimal binary AXML: header + UTF-8 string pool with the
    /// template placeholders, a resource map, and an
    /// `<application>` element carrying `android:debuggable="false"`
    /// (as the real template manifest does) plus a label attribute
    /// that must never be touched by the debuggable flip.
    fn fake_axml() -> Vec<u8> {
        fake_axml_full(Some(false), true, "debuggable", true)
    }

    /// `debuggable: None` builds an old-template manifest with no
    /// debuggable attribute at all. `resource_map` controls the
    /// 0x0180 chunk mapping the attribute name to 0x0101000f;
    /// `attr_name` can obscure the name so only the resource id
    /// identifies it; `raw_value` controls the raw string index.
    fn fake_axml_full(
        debuggable: Option<bool>,
        resource_map: bool,
        attr_name: &str,
        raw_value: bool,
    ) -> Vec<u8> {
        let strings = [
            ANDROID_TEMPLATE_PACKAGE,
            ANDROID_TEMPLATE_LABEL,
            "android.intent.action.MAIN",
            "io.github.rippelz.rustudio.documents",
            "application",
            attr_name,
            ANDROID_NAMESPACE,
            "false",
            "true",
            "label",
        ];
        let index = |s: &str| strings.iter().position(|x| *x == s).unwrap() as u32;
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

        let mut chunks = pool;
        if resource_map {
            let size = 8 + strings.len() * 4;
            chunks.extend_from_slice(&0x0180u16.to_le_bytes());
            chunks.extend_from_slice(&8u16.to_le_bytes());
            chunks.extend_from_slice(&(size as u32).to_le_bytes());
            for s in strings {
                let id = if s == attr_name { ANDROID_ATTR_DEBUGGABLE } else { 0 };
                chunks.extend_from_slice(&id.to_le_bytes());
            }
        }
        // <application> start element: node header (16) + attrExt
        // (20), then 20-byte attributes.
        let mut attributes: Vec<[u8; 20]> = Vec::new();
        let attribute = |namespace: u32, name: u32, raw: u32, data_type: u8, value: u32| {
            let mut attr = [0u8; 20];
            attr[0..4].copy_from_slice(&namespace.to_le_bytes());
            attr[4..8].copy_from_slice(&name.to_le_bytes());
            attr[8..12].copy_from_slice(&raw.to_le_bytes());
            attr[12..14].copy_from_slice(&8u16.to_le_bytes());
            attr[15] = data_type;
            attr[16..20].copy_from_slice(&value.to_le_bytes());
            attr
        };
        if let Some(value) = debuggable {
            let raw = if raw_value {
                index(if value { "true" } else { "false" })
            } else {
                0xffff_ffff
            };
            attributes.push(attribute(
                index(ANDROID_NAMESPACE),
                index(attr_name),
                raw,
                0x12,
                if value { 0xffff_ffff } else { 0 },
            ));
        }
        // Decoy: android:label, typed as a string reference.
        attributes.push(attribute(
            index(ANDROID_NAMESPACE),
            index("label"),
            index(ANDROID_TEMPLATE_LABEL),
            0x03,
            index(ANDROID_TEMPLATE_LABEL),
        ));
        let element_size = 36 + attributes.len() * 20;
        chunks.extend_from_slice(&0x0102u16.to_le_bytes());
        chunks.extend_from_slice(&16u16.to_le_bytes());
        chunks.extend_from_slice(&(element_size as u32).to_le_bytes());
        chunks.extend_from_slice(&0u32.to_le_bytes()); // line number
        chunks.extend_from_slice(&0xffff_ffffu32.to_le_bytes()); // comment
        chunks.extend_from_slice(&0xffff_ffffu32.to_le_bytes()); // namespace
        chunks.extend_from_slice(&index("application").to_le_bytes());
        chunks.extend_from_slice(&20u16.to_le_bytes()); // attributeStart
        chunks.extend_from_slice(&20u16.to_le_bytes()); // attributeSize
        chunks.extend_from_slice(&(attributes.len() as u16).to_le_bytes());
        chunks.extend_from_slice(&0u16.to_le_bytes()); // idIndex
        chunks.extend_from_slice(&0u16.to_le_bytes()); // classIndex
        chunks.extend_from_slice(&0u16.to_le_bytes()); // styleIndex
        for attr in &attributes {
            chunks.extend_from_slice(attr);
        }
        // </application> end element.
        chunks.extend_from_slice(&0x0103u16.to_le_bytes());
        chunks.extend_from_slice(&16u16.to_le_bytes());
        chunks.extend_from_slice(&24u32.to_le_bytes());
        chunks.extend_from_slice(&0u32.to_le_bytes());
        chunks.extend_from_slice(&0xffff_ffffu32.to_le_bytes());
        chunks.extend_from_slice(&0xffff_ffffu32.to_le_bytes());
        chunks.extend_from_slice(&index("application").to_le_bytes());

        let mut axml = Vec::new();
        axml.extend_from_slice(&0x0008_0003u32.to_le_bytes());
        axml.extend_from_slice(&((8 + chunks.len()) as u32).to_le_bytes());
        axml.extend_from_slice(&chunks);
        axml
    }

    /// The `<application>` attributes as
    /// `(name, raw string or None, dataType, data)`, parsed back
    /// independently of the patcher so tests assert what an Android
    /// reader would see.
    fn axml_application_attributes(axml: &[u8]) -> Vec<(String, Option<String>, u8, u32)> {
        let strings = parse_axml_string_pool(axml).unwrap().strings;
        let mut out = Vec::new();
        for (at, kind, _, size) in axml_chunks(axml).unwrap() {
            if kind != 0x0102
                || strings[axml_u32le(axml, at + 20).unwrap() as usize] != "application"
            {
                continue;
            }
            let attributes_at = at + 16 + axml_u16le(axml, at + 24).unwrap() as usize;
            let attribute_size = axml_u16le(axml, at + 26).unwrap() as usize;
            let attribute_count = axml_u16le(axml, at + 28).unwrap() as usize;
            assert!(attributes_at + attribute_count * attribute_size <= at + size);
            for i in 0..attribute_count {
                let attr = attributes_at + i * attribute_size;
                let raw = axml_u32le(axml, attr + 8).unwrap();
                out.push((
                    strings[axml_u32le(axml, attr + 4).unwrap() as usize].clone(),
                    (raw != 0xffff_ffff).then(|| strings[raw as usize].clone()),
                    axml[attr + 15],
                    axml_u32le(axml, attr + 16).unwrap(),
                ));
            }
        }
        out
    }

    fn axml_debuggable(axml: &[u8]) -> Option<bool> {
        axml_application_attributes(axml)
            .into_iter()
            .find(|(name, _, _, _)| name == "debuggable")
            .map(|(_, _, data_type, data)| {
                assert_eq!(data_type, 0x12, "debuggable must stay a typed boolean");
                data != 0
            })
    }

    fn fake_template_apk() -> Vec<u8> {
        fake_template_apk_with_manifest(fake_axml())
    }

    fn fake_template_apk_with_manifest(manifest: Vec<u8>) -> Vec<u8> {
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
                data: manifest,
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
            // A stale/reused template must not smuggle a previous
            // game's payload or contents into this export.
            ZipEntry {
                name: ANDROID_PAYLOAD_ASSET.into(),
                data: b"old payload".to_vec(),
                stored: false,
                external_attrs: 0,
            },
            ZipEntry {
                name: format!("{ANDROID_CONTENTS_PREFIX}old-game.txt"),
                data: b"old contents".to_vec(),
                stored: false,
                external_attrs: 0,
            },
            ZipEntry {
                name: format!("{ANDROID_GAMEASSETING_PREFIX}123"),
                data: b"old asset".to_vec(),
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
        // Contents/gameasseting copied in at export; the template's
        // stale copies are gone.
        assert!(
            names.contains(&"assets/contents/content/textures/a.txt"),
            "{names:?}"
        );
        assert!(
            names.contains(&"assets/contents/gameasseting/999"),
            "{names:?}"
        );
        assert!(!names.iter().any(|n| n.contains("old-game")), "{names:?}");
        assert!(
            !names.contains(&"assets/contents/gameasseting/123"),
            "{names:?}"
        );
        let tex = entries
            .iter()
            .find(|e| e.name == "assets/contents/content/textures/a.txt")
            .unwrap();
        assert_eq!(tex.data, b"tex");
        let asset = entries
            .iter()
            .find(|e| e.name == "assets/contents/gameasseting/999")
            .unwrap();
        assert_eq!(asset.data, b"asset", "game asset wins over contents copy");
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
            // Frame carries places/manifest/icon only; contents and
            // assets are APK entries listed in the manifest.
            assert!(loaded.assets.is_empty() && loaded.contents.is_empty());
            assert_eq!(
                loaded.manifest.apk_contents,
                vec!["content/textures/a.txt".to_string()]
            );
            assert_eq!(loaded.manifest.apk_gameasseting, vec!["999".to_string()]);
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
        assert!(
            text.contains("org.rustudio.standalone.mygame.documents"),
            "{text}"
        );
        assert!(
            !text.contains("io.github.rippelz.rustudio.documents"),
            "{text}"
        );
        // Debug logs off by default: not debuggable, run-as denied.
        assert_eq!(axml_debuggable(manifest), Some(false));
        // Launcher icon replaced with the profile icon.
        let icon = &entries
            .iter()
            .find(|e| e.name.contains("ic_launcher"))
            .unwrap()
            .data;
        assert_eq!(icon, &payload.icon.clone().unwrap());
    }

    #[test]
    fn axml_debuggable_flips_on_and_off() {
        // Template ships debuggable=false; Debug logs on flips the
        // typed boolean (and its raw string) to true, off flips a
        // true template back to false so protection never depends
        // on the template having been built right.
        let on = set_axml_debuggable(&fake_axml(), true).unwrap();
        assert_eq!(axml_debuggable(&on), Some(true));
        let attrs = axml_application_attributes(&on);
        let debuggable = attrs.iter().find(|(name, _, _, _)| name == "debuggable").unwrap();
        assert_eq!(debuggable.1.as_deref(), Some("true"), "raw value follows typed value");
        assert_eq!(debuggable.3, 0xffff_ffff);
        // The neighbouring label attribute is untouched.
        let label = attrs.iter().find(|(name, _, _, _)| name == "label").unwrap();
        assert_eq!(label.1.as_deref(), Some(ANDROID_TEMPLATE_LABEL));
        assert_eq!(label.2, 0x03);

        let off = set_axml_debuggable(&on, false).unwrap();
        assert_eq!(axml_debuggable(&off), Some(false));
        let attrs = axml_application_attributes(&off);
        let debuggable = attrs.iter().find(|(name, _, _, _)| name == "debuggable").unwrap();
        assert_eq!(debuggable.1.as_deref(), Some("false"));
        assert_eq!(debuggable.3, 0);

        // A template built debuggable=true is forced off by a
        // default (Debug logs off) export.
        let true_template = fake_axml_full(Some(true), true, "debuggable", true);
        assert_eq!(axml_debuggable(&true_template), Some(true));
        let forced_off = set_axml_debuggable(&true_template, false).unwrap();
        assert_eq!(axml_debuggable(&forced_off), Some(false));
    }

    #[test]
    fn axml_debuggable_found_by_name_or_resource_id() {
        // No resource map: the android-namespace name identifies it.
        let by_name = fake_axml_full(Some(false), false, "debuggable", true);
        let on = set_axml_debuggable(&by_name, true).unwrap();
        assert_eq!(axml_debuggable(&on), Some(true));

        // Obscured name: only resource id 0x0101000f identifies it.
        let by_id = fake_axml_full(Some(false), true, "obscured", true);
        let on = set_axml_debuggable(&by_id, true).unwrap();
        let attrs = axml_application_attributes(&on);
        let attr = attrs.iter().find(|(name, _, _, _)| name == "obscured").unwrap();
        assert_eq!((attr.2, attr.3), (0x12, 0xffff_ffff));
        assert_eq!(attr.1.as_deref(), Some("true"));

        // No raw string value: it stays absent, typed value flips.
        let no_raw = fake_axml_full(Some(false), true, "debuggable", false);
        let on = set_axml_debuggable(&no_raw, true).unwrap();
        assert_eq!(axml_debuggable(&on), Some(true));
        let attrs = axml_application_attributes(&on);
        let attr = attrs.iter().find(|(name, _, _, _)| name == "debuggable").unwrap();
        assert_eq!(attr.1, None);
    }

    #[test]
    fn axml_debuggable_absent_old_template() {
        // Old template without the attribute: absent already means
        // not debuggable, so Debug logs off passes through as-is...
        let old = fake_axml_full(None, true, "debuggable", true);
        assert_eq!(axml_debuggable(&old), None);
        let off = set_axml_debuggable(&old, false).unwrap();
        assert_eq!(off, old);
        // ...but Debug logs on is a clear error naming the rebuild,
        // never a silently non-debuggable APK.
        let err = set_axml_debuggable(&old, true).unwrap_err();
        assert!(err.contains("Debug logs is on"), "{err}");
        assert!(err.contains("android:debuggable"), "{err}");
        assert!(err.contains("build-android.sh"), "{err}");
        assert!(err.contains("No APK was written"), "{err}");

        // A manifest too corrupt to parse errors either way, so an
        // unknown debuggable state is never shipped.
        assert!(set_axml_debuggable(&fake_axml()[..10], false).is_err());
        assert!(set_axml_debuggable(b"not axml at all", true).is_err());
    }

    #[test]
    fn apk_injection_respects_debug_logs_profile() {
        let key = PayloadKey::from_bytes([7u8; 32]);
        let manifest_of = |apk: &[u8]| {
            read_zip(apk)
                .unwrap()
                .into_iter()
                .find(|e| e.name == "AndroidManifest.xml")
                .unwrap()
                .data
        };

        // Off/default: debuggable=false (run-as denied).
        let (profile, payload) = sample_payload(TargetPlatform::Android);
        assert!(!profile.debug_logs);
        let (apk, _) = inject_apk_payload(&fake_template_apk(), &profile, &payload, &key).unwrap();
        assert_eq!(axml_debuggable(&manifest_of(&apk)), Some(false));

        // On: debuggable=true (run-as works for testing), and the
        // package/label rewrite still happened around the flip.
        let (mut profile, payload) = sample_payload(TargetPlatform::Android);
        profile.debug_logs = true;
        let (apk, _) = inject_apk_payload(&fake_template_apk(), &profile, &payload, &key).unwrap();
        let manifest = manifest_of(&apk);
        assert_eq!(axml_debuggable(&manifest), Some(true));
        let text = String::from_utf8_lossy(&manifest);
        assert!(text.contains("org.rustudio.standalone.mygame"), "{text}");

        // Old template (no attribute) + Debug logs on: export
        // fails telling the user to rebuild the template.
        let old_template =
            fake_template_apk_with_manifest(fake_axml_full(None, true, "debuggable", true));
        let err = inject_apk_payload(&old_template, &profile, &payload, &key).unwrap_err();
        assert!(err.contains("Debug logs is on"), "{err}");
        assert!(err.contains("build-android.sh"), "{err}");

        // Old template + Debug logs off: fine, absent means false.
        let (profile, payload) = sample_payload(TargetPlatform::Android);
        let (apk, _) = inject_apk_payload(&old_template, &profile, &payload, &key).unwrap();
        assert_eq!(axml_debuggable(&manifest_of(&apk)), None);
    }

    #[test]
    fn apk_main_lib_without_slot_fails() {
        // Helper libs are skipped, but the main lib carrying no
        // slot (dead-code-eliminated) must fail loudly instead of
        // shipping an unopenable APK.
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
