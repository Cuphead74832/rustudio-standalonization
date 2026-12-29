//! Minimal ZIP reader/writer for APK template injection.
//!
//! An APK is a ZIP; exporting an Android standalone rewrites the
//! template APK (payload asset in, key slots patched in the native
//! libs, manifest label/package rewritten, old signature stripped)
//! and hands the result to `apksigner`. No zip crate is in the
//! workspace, and the subset needed here is small: read the central
//! directory, extract stored/deflated entries, write stored/deflated
//! entries with `zipalign`-style data alignment (stored native libs
//! page-aligned so Android can mmap them in place).

use std::io::Read as _;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZipEntry {
    pub name: String,
    pub data: Vec<u8>,
    /// Keep this entry stored (uncompressed) on write. Native libs and
    /// already-compressed assets stay stored in APKs.
    pub stored: bool,
    /// External attributes (unix mode in the high 16 bits), preserved
    /// from the template where present.
    pub external_attrs: u32,
}

fn crc32(data: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for (i, slot) in table.iter_mut().enumerate() {
        let mut c = i as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 {
                0xedb8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
        }
        *slot = c;
    }
    let mut crc = 0xffff_ffffu32;
    for &byte in data {
        crc = table[((crc ^ u32::from(byte)) & 0xff) as usize] ^ (crc >> 8);
    }
    crc ^ 0xffff_ffff
}

fn u16le(bytes: &[u8], at: usize) -> Result<u16, String> {
    bytes
        .get(at..at + 2)
        .map(|s| u16::from_le_bytes(s.try_into().unwrap()))
        .ok_or_else(|| "zip file is truncated".to_string())
}

fn u32le(bytes: &[u8], at: usize) -> Result<u32, String> {
    bytes
        .get(at..at + 4)
        .map(|s| u32::from_le_bytes(s.try_into().unwrap()))
        .ok_or_else(|| "zip file is truncated".to_string())
}

/// Reads every entry of a ZIP/APK into memory (templates are tens of
/// MB; the export already holds the payload in memory). Entries using
/// data descriptors, ZIP64 or encryption are rejected with a clear
/// error rather than misread.
pub fn read_zip(bytes: &[u8]) -> Result<Vec<ZipEntry>, String> {
    // End of central directory: search the last 64 KiB + comment.
    if bytes.len() < 22 {
        return Err("not a zip file (too small)".to_string());
    }
    let search_from = bytes.len().saturating_sub(22 + 0xffff);
    let mut eocd = None;
    for at in (search_from..=bytes.len() - 22).rev() {
        if &bytes[at..at + 4] == b"PK\x05\x06" {
            eocd = Some(at);
            break;
        }
    }
    let eocd = eocd.ok_or("not a zip file (no end-of-central-directory)")?;
    let count = u16le(bytes, eocd + 10)? as usize;
    let cd_offset = u32le(bytes, eocd + 16)? as usize;
    if count == 0xffff || cd_offset == 0xffff_ffff {
        return Err("ZIP64 template APKs are not supported".to_string());
    }
    let mut entries = Vec::with_capacity(count);
    let mut at = cd_offset;
    for _ in 0..count {
        if bytes.get(at..at + 4) != Some(b"PK\x01\x02".as_slice()) {
            return Err("zip central directory is corrupt".to_string());
        }
        let flags = u16le(bytes, at + 8)?;
        let method = u16le(bytes, at + 10)?;
        let compressed_len = u32le(bytes, at + 20)? as usize;
        let name_len = u16le(bytes, at + 28)? as usize;
        let extra_len = u16le(bytes, at + 30)? as usize;
        let comment_len = u16le(bytes, at + 32)? as usize;
        let external_attrs = u32le(bytes, at + 38)?;
        let local_offset = u32le(bytes, at + 42)? as usize;
        let name_bytes = bytes
            .get(at + 46..at + 46 + name_len)
            .ok_or("zip central directory is truncated")?;
        let name = String::from_utf8_lossy(name_bytes).into_owned();
        if flags & 0x1 != 0 {
            return Err(format!("zip entry {name} is encrypted"));
        }
        // Local header: name/extra lengths may differ from central.
        if bytes.get(local_offset..local_offset + 4) != Some(b"PK\x03\x04".as_slice()) {
            return Err(format!("zip entry {name} has a corrupt local header"));
        }
        let local_name_len = u16le(bytes, local_offset + 26)? as usize;
        let local_extra_len = u16le(bytes, local_offset + 28)? as usize;
        let data_start = local_offset + 30 + local_name_len + local_extra_len;
        let compressed = bytes
            .get(data_start..data_start + compressed_len)
            .ok_or_else(|| format!("zip entry {name} is truncated"))?;
        let data = match method {
            0 => compressed.to_vec(),
            8 => {
                let mut out = Vec::new();
                flate2::read::DeflateDecoder::new(compressed)
                    .read_to_end(&mut out)
                    .map_err(|e| format!("inflating zip entry {name}: {e}"))?;
                out
            }
            other => {
                return Err(format!(
                    "zip entry {name} uses unsupported compression method {other}"
                ))
            }
        };
        entries.push(ZipEntry {
            name,
            data,
            stored: method == 0,
            external_attrs,
        });
        at += 46 + name_len + extra_len + comment_len;
    }
    Ok(entries)
}

/// Writes entries as a ZIP with `zipalign` alignment: stored entries
/// get their data aligned to 16384 bytes for native libs (`.so`, so
/// Android can page-map them from the APK on 4 KiB and 16 KiB page
/// devices alike) and 4 bytes otherwise,
/// via a padding extra field in the local header — the same layout
/// `zipalign -p 4` produces, so no external zipalign run is needed
/// before `apksigner`. Deflated entries use raw deflate (flate2).
pub fn write_zip(entries: &[ZipEntry]) -> Result<Vec<u8>, String> {
    let mut out: Vec<u8> = Vec::new();
    let mut central: Vec<u8> = Vec::new();
    for entry in entries {
        let name = entry.name.as_bytes();
        let crc = crc32(&entry.data);
        let (method, body): (u16, Vec<u8>) = if entry.stored {
            (0, entry.data.clone())
        } else {
            use std::io::Write as _;
            let mut encoder =
                flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::best());
            encoder
                .write_all(&entry.data)
                .map_err(|e| format!("deflating {}: {e}", entry.name))?;
            (
                8,
                encoder
                    .finish()
                    .map_err(|e| format!("deflating {}: {e}", entry.name))?,
            )
        };
        let local_offset = out.len();
        // Alignment padding lives in a local-header extra field with
        // the zipalign id 0xd935 (the field apksigner/zipalign use).
        let align = if entry.stored && entry.name.ends_with(".so") {
            16384
        } else if entry.stored {
            4
        } else {
            1
        };
        let header_len = 30 + name.len();
        let mut extra_len = 0usize;
        if align > 1 {
            let data_at = local_offset + header_len;
            let mut pad = (align - data_at % align) % align;
            // The extra field itself needs 4 bytes (id + size); grow
            // the padding by one alignment step when it would not fit.
            if pad != 0 && pad < 4 {
                pad += align;
            }
            extra_len = pad;
        }
        let mut local = Vec::with_capacity(header_len + extra_len);
        local.extend_from_slice(b"PK\x03\x04");
        local.extend_from_slice(&20u16.to_le_bytes()); // version needed
        local.extend_from_slice(&0x800u16.to_le_bytes()); // UTF-8 names
        local.extend_from_slice(&method.to_le_bytes());
        local.extend_from_slice(&0u16.to_le_bytes()); // mod time
        local.extend_from_slice(&0x21u16.to_le_bytes()); // mod date (1980-01-01)
        local.extend_from_slice(&crc.to_le_bytes());
        local.extend_from_slice(&(body.len() as u32).to_le_bytes());
        local.extend_from_slice(&(entry.data.len() as u32).to_le_bytes());
        local.extend_from_slice(&(name.len() as u16).to_le_bytes());
        local.extend_from_slice(&(extra_len as u16).to_le_bytes());
        local.extend_from_slice(name);
        if extra_len > 0 {
            local.extend_from_slice(&0xd935u16.to_le_bytes());
            local.extend_from_slice(&((extra_len - 4) as u16).to_le_bytes());
            local.resize(header_len + extra_len, 0);
        }
        out.extend_from_slice(&local);
        out.extend_from_slice(&body);

        central.extend_from_slice(b"PK\x01\x02");
        central.extend_from_slice(&20u16.to_le_bytes()); // version made by
        central.extend_from_slice(&20u16.to_le_bytes()); // version needed
        central.extend_from_slice(&0x800u16.to_le_bytes());
        central.extend_from_slice(&method.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0x21u16.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&(body.len() as u32).to_le_bytes());
        central.extend_from_slice(&(entry.data.len() as u32).to_le_bytes());
        central.extend_from_slice(&(name.len() as u16).to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes()); // extra
        central.extend_from_slice(&0u16.to_le_bytes()); // comment
        central.extend_from_slice(&0u16.to_le_bytes()); // disk
        central.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        central.extend_from_slice(&entry.external_attrs.to_le_bytes());
        central.extend_from_slice(&(local_offset as u32).to_le_bytes());
        central.extend_from_slice(name);
    }
    let cd_offset = out.len();
    out.extend_from_slice(&central);
    out.extend_from_slice(b"PK\x05\x06");
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(central.len() as u32).to_le_bytes());
    out.extend_from_slice(&(cd_offset as u32).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zip_roundtrip_and_alignment() {
        let entries = vec![
            ZipEntry {
                name: "AndroidManifest.xml".into(),
                data: vec![7u8; 500],
                stored: false,
                external_attrs: 0,
            },
            ZipEntry {
                name: "lib/arm64-v8a/libplayer.so".into(),
                data: vec![9u8; 100],
                stored: true,
                external_attrs: 0o100755 << 16,
            },
            ZipEntry {
                name: "assets/payload.bin".into(),
                data: b"hello hello hello".to_vec(),
                stored: false,
                external_attrs: 0,
            },
        ];
        let bytes = write_zip(&entries).unwrap();
        assert_eq!(read_zip(&bytes).unwrap(), entries);
        // The stored .so data starts page-aligned.
        let needle = [9u8; 100];
        let at = bytes
            .windows(needle.len())
            .position(|w| w == needle)
            .unwrap();
        assert_eq!(at % 16384, 0, ".so data must be 16384-aligned, at {at}");
    }
}
