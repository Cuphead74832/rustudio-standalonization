//! The payload frame appended to a template executable.
//!
//! Layout: `[magic 8][flags 1][nonce 16][tag 32][body_len u64 LE][body]
//! [frame_len u64 LE][magic 8]`. The footer lets a standalone find its
//! payload from the end of its own exe without knowing the template size.
//! The body is the serialized [`Payload`] (manifest JSON plus length-
//! prefixed place/asset/content entries), zlib-compressed with flate2.
//!
//! When `profile.obfuscate` is set, the compressed body is XORed with a
//! blake3 keystream (keyed hash of nonce and block counter) and the tag
//! is a keyed blake3 MAC over nonce and ciphertext; otherwise the tag is
//! a plain blake3 hash of the body. Either way the tag is verified before
//! decompression, so a truncated or tampered payload is an error, never
//! silently half-loaded.
//!
//! Honesty note: the obfuscation key is compiled into every standalone,
//! so this is obfuscation, not encryption against the person holding the
//! exe. It makes casually extracting the `.rbxl` (strings/unzip) fail and
//! raises the bar to reverse-engineering the template; it cannot do more
//! while the game must run offline with no external secret.

use crate::{Payload, PlaceEntry, StandaloneManifest};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

const MAGIC: &[u8; 8] = b"RUSTDLN1";
const FLAG_OBFUSCATED: u8 = 1;
const HEADER_LEN: usize = 8 + 1 + 16 + 32 + 8;
const FOOTER_LEN: usize = 8 + 8;
/// Decompressed payload ceiling; a real export is far below this, and the
/// cap keeps a crafted frame from expanding without bound.
const MAX_INNER_LEN: u64 = 2 << 30;

fn obfuscation_key() -> [u8; 32] {
    *blake3::hash(b"rustudio-standalone payload obfuscation key v1").as_bytes()
}

fn fresh_nonce() -> [u8; 16] {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"rustudio-standalone payload nonce");
    hasher.update(&nanos.to_le_bytes());
    hasher.update(&std::process::id().to_le_bytes());
    hasher.update(&counter.to_le_bytes());
    let hash = hasher.finalize();
    let mut nonce = [0u8; 16];
    nonce.copy_from_slice(&hash.as_bytes()[..16]);
    nonce
}

fn keystream_xor(data: &mut [u8], nonce: &[u8; 16]) {
    let key = obfuscation_key();
    for (i, chunk) in data.chunks_mut(32).enumerate() {
        let mut input = Vec::with_capacity(16 + 8);
        input.extend_from_slice(nonce);
        input.extend_from_slice(&(i as u64).to_le_bytes());
        let block = blake3::keyed_hash(&key, &input);
        for (byte, key_byte) in chunk.iter_mut().zip(block.as_bytes()) {
            *byte ^= key_byte;
        }
    }
}

fn tag_for(obfuscated: bool, nonce: &[u8; 16], body: &[u8]) -> [u8; 32] {
    if obfuscated {
        let mut input = Vec::with_capacity(16 + body.len());
        input.extend_from_slice(nonce);
        input.extend_from_slice(body);
        *blake3::keyed_hash(&obfuscation_key(), &input).as_bytes()
    } else {
        *blake3::hash(body).as_bytes()
    }
}

// ------------------------------------------------------- inner serialization

fn write_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn write_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn write_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    write_u64(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

fn write_str(out: &mut Vec<u8>, text: &str) {
    write_bytes(out, text.as_bytes());
}

fn serialize_inner(payload: &Payload) -> Result<Vec<u8>, String> {
    let manifest =
        serde_json::to_vec(&payload.manifest).map_err(|e| format!("manifest: {e}"))?;
    let mut out = Vec::new();
    write_bytes(&mut out, &manifest);
    write_u32(&mut out, payload.places.len() as u32);
    for (entry, bytes) in &payload.places {
        write_u64(&mut out, entry.place_id);
        write_str(&mut out, &entry.file_name);
        write_bytes(&mut out, bytes);
    }
    for section in [&payload.assets, &payload.contents] {
        write_u32(&mut out, section.len() as u32);
        for (name, bytes) in section {
            write_str(&mut out, name);
            write_bytes(&mut out, bytes);
        }
    }
    match &payload.icon {
        Some(icon) => {
            write_u32(&mut out, 1);
            write_bytes(&mut out, icon);
        }
        None => write_u32(&mut out, 0),
    }
    Ok(out)
}

struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, len: usize) -> Result<&'a [u8], String> {
        let end = self
            .pos
            .checked_add(len)
            .filter(|end| *end <= self.bytes.len())
            .ok_or_else(|| "payload is truncated".to_string())?;
        let slice = &self.bytes[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    fn u64(&mut self) -> Result<u64, String> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }

    fn bytes(&mut self) -> Result<Vec<u8>, String> {
        let len = self.u64()?;
        let len = usize::try_from(len).map_err(|_| "payload entry is too large".to_string())?;
        Ok(self.take(len)?.to_vec())
    }

    fn string(&mut self) -> Result<String, String> {
        String::from_utf8(self.bytes()?).map_err(|_| "payload name is not UTF-8".to_string())
    }

    fn count(&mut self) -> Result<u32, String> {
        let count = self.u32()?;
        // Every entry carries at least a length prefix, so a count larger
        // than the remaining bytes cannot be real.
        if u64::from(count) > (self.bytes.len() - self.pos) as u64 {
            return Err("payload entry count is impossible".to_string());
        }
        Ok(count)
    }
}

fn deserialize_inner(bytes: &[u8]) -> Result<Payload, String> {
    let mut reader = Reader { bytes, pos: 0 };
    let manifest_bytes = reader.bytes()?;
    let manifest: StandaloneManifest =
        serde_json::from_slice(&manifest_bytes).map_err(|e| format!("manifest: {e}"))?;
    let mut places = Vec::new();
    for _ in 0..reader.count()? {
        let place_id = reader.u64()?;
        let file_name = reader.string()?;
        let data = reader.bytes()?;
        places.push((PlaceEntry { place_id, file_name }, data));
    }
    let mut sections = Vec::new();
    for _ in 0..2 {
        let mut section = Vec::new();
        for _ in 0..reader.count()? {
            let name = reader.string()?;
            let data = reader.bytes()?;
            section.push((name, data));
        }
        sections.push(section);
    }
    // Icon section (absent in payloads written before it existed).
    let icon = if reader.pos < bytes.len() {
        match reader.u32()? {
            0 => None,
            1 => Some(reader.bytes()?),
            _ => return Err("payload icon flag is invalid".to_string()),
        }
    } else {
        None
    };
    if reader.pos != bytes.len() {
        return Err("payload has trailing bytes".to_string());
    }
    let mut sections = sections.into_iter();
    Ok(Payload {
        manifest,
        places,
        assets: sections.next().unwrap(),
        contents: sections.next().unwrap(),
        icon,
    })
}

// ------------------------------------------------------------------- framing

/// Serializes, compresses and (when the profile asks) obfuscates a
/// payload into the frame that is appended to a template exe.
pub fn pack_payload(payload: &Payload) -> Result<Vec<u8>, String> {
    let inner = serialize_inner(payload)?;
    let mut encoder =
        flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
    encoder
        .write_all(&inner)
        .map_err(|e| format!("compressing payload: {e}"))?;
    let mut body = encoder
        .finish()
        .map_err(|e| format!("compressing payload: {e}"))?;

    let obfuscated = payload.manifest.profile.obfuscate;
    let nonce = if obfuscated { fresh_nonce() } else { [0u8; 16] };
    if obfuscated {
        keystream_xor(&mut body, &nonce);
    }
    let tag = tag_for(obfuscated, &nonce, &body);

    let frame_len = HEADER_LEN + body.len() + FOOTER_LEN;
    let mut frame = Vec::with_capacity(frame_len);
    frame.extend_from_slice(MAGIC);
    frame.push(if obfuscated { FLAG_OBFUSCATED } else { 0 });
    frame.extend_from_slice(&nonce);
    frame.extend_from_slice(&tag);
    frame.extend_from_slice(&(body.len() as u64).to_le_bytes());
    frame.extend_from_slice(&body);
    frame.extend_from_slice(&(frame_len as u64).to_le_bytes());
    frame.extend_from_slice(MAGIC);
    Ok(frame)
}

/// Where the payload frame starts in `bytes`, when the footer at the very
/// end names one.
fn frame_start(bytes: &[u8]) -> Option<usize> {
    if bytes.len() < HEADER_LEN + FOOTER_LEN {
        return None;
    }
    let footer = &bytes[bytes.len() - FOOTER_LEN..];
    if &footer[8..] != MAGIC {
        return None;
    }
    let frame_len = u64::from_le_bytes(footer[..8].try_into().unwrap());
    let frame_len = usize::try_from(frame_len).ok()?;
    if frame_len < HEADER_LEN + FOOTER_LEN || frame_len > bytes.len() {
        return None;
    }
    let start = bytes.len() - frame_len;
    (bytes[start..start + 8] == *MAGIC).then_some(start)
}

/// Inverse of [`pack_payload`]. Accepts either a bare frame or a whole
/// exe with the frame appended.
pub fn unpack_payload(bytes: &[u8]) -> Result<Payload, String> {
    let start = frame_start(bytes).ok_or_else(|| "no standalone payload found".to_string())?;
    let frame = &bytes[start..];
    let flags = frame[8];
    let obfuscated = flags & FLAG_OBFUSCATED != 0;
    let mut nonce = [0u8; 16];
    nonce.copy_from_slice(&frame[9..25]);
    let tag = &frame[25..57];
    let body_len = u64::from_le_bytes(frame[57..65].try_into().unwrap());
    let body_len =
        usize::try_from(body_len).map_err(|_| "payload body is too large".to_string())?;
    if HEADER_LEN + body_len + FOOTER_LEN != frame.len() {
        return Err("payload frame length does not add up".to_string());
    }
    let mut body = frame[HEADER_LEN..HEADER_LEN + body_len].to_vec();
    if tag_for(obfuscated, &nonce, &body).as_slice() != tag {
        return Err("payload integrity check failed (corrupt or tampered)".to_string());
    }
    if obfuscated {
        keystream_xor(&mut body, &nonce);
    }
    let mut decoder = flate2::read::ZlibDecoder::new(&body[..]).take(MAX_INNER_LEN + 1);
    let mut inner = Vec::new();
    decoder
        .read_to_end(&mut inner)
        .map_err(|e| format!("decompressing payload: {e}"))?;
    if inner.len() as u64 > MAX_INNER_LEN {
        return Err("payload decompresses beyond the size ceiling".to_string());
    }
    deserialize_inner(&inner)
}

/// Copies the template executable to `out` with the payload appended. A
/// payload already appended to the template is stripped first, so
/// re-exporting over a previous standalone replaces it. The template's
/// file permissions (the executable bit) carry over on Unix.
pub fn append_payload_to_exe(
    template: &Path,
    out: &Path,
    payload: &Payload,
) -> Result<(), String> {
    let mut exe = std::fs::read(template)
        .map_err(|e| format!("reading template {}: {e}", template.display()))?;
    if let Some(start) = frame_start(&exe) {
        exe.truncate(start);
    }
    exe.extend_from_slice(&pack_payload(payload)?);
    if let Some(parent) = out.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("creating {}: {e}", parent.display()))?;
        }
    }
    std::fs::write(out, &exe).map_err(|e| format!("writing {}: {e}", out.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(metadata) = std::fs::metadata(template) {
            let _ = std::fs::set_permissions(
                out,
                std::fs::Permissions::from_mode(metadata.permissions().mode()),
            );
        }
    }
    Ok(())
}

/// The payload appended to the exe at `path`, or `None` when the file
/// carries none (a bare template). A frame that is present but corrupt
/// is an error.
pub fn read_payload_from_exe(path: &Path) -> Result<Option<Payload>, String> {
    let mut file = std::fs::File::open(path)
        .map_err(|e| format!("opening {}: {e}", path.display()))?;
    let len = file
        .metadata()
        .map_err(|e| format!("reading {}: {e}", path.display()))?
        .len();
    if len < (HEADER_LEN + FOOTER_LEN) as u64 {
        return Ok(None);
    }
    let mut footer = [0u8; FOOTER_LEN];
    file.seek(SeekFrom::Start(len - FOOTER_LEN as u64))
        .and_then(|_| file.read_exact(&mut footer))
        .map_err(|e| format!("reading {}: {e}", path.display()))?;
    if &footer[8..] != MAGIC {
        return Ok(None);
    }
    let frame_len = u64::from_le_bytes(footer[..8].try_into().unwrap());
    if frame_len < (HEADER_LEN + FOOTER_LEN) as u64 || frame_len > len {
        return Err(format!("{}: payload frame length is impossible", path.display()));
    }
    let mut frame = vec![0u8; frame_len as usize];
    file.seek(SeekFrom::Start(len - frame_len))
        .and_then(|_| file.read_exact(&mut frame))
        .map_err(|e| format!("reading {}: {e}", path.display()))?;
    if &frame[..8] != MAGIC {
        return Err(format!("{}: payload frame is corrupt", path.display()));
    }
    unpack_payload(&frame).map(Some)
}

/// [`read_payload_from_exe`] on the running executable: how a standalone
/// finds its own game at startup. `None` for the studio and for a bare
/// template run directly.
pub fn read_payload_from_current_exe() -> Result<Option<Payload>, String> {
    let exe = std::env::current_exe().map_err(|e| format!("locating own exe: {e}"))?;
    read_payload_from_exe(&exe)
}
