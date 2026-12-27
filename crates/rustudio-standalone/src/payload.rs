//! The payload frame appended to a template executable.
//!
//! Layout: `[magic 8][flags 1][nonce 16][tag 32][body_len u64 LE][body]
//! [frame_len u64 LE][magic 8]`. The footer lets a standalone find its
//! payload from the end of its own exe without knowing the template size.
//! The body is the serialized [`Payload`] (manifest JSON plus length-
//! prefixed place/asset/content entries), zlib-compressed with flate2.
//!
//! Obfuscation is mandatory for every new export (there is no opt-out):
//! the compressed body is XORed with a blake3 keystream (keyed hash of
//! nonce and block counter) and the tag is a keyed blake3 MAC over nonce
//! and ciphertext. Packing without a session key is an error, never a
//! plain frame, and a stored `profile.obfuscate = false` is ignored.
//!
//! Legacy plain frames (written by old exports that used the removed
//! opt-out, tag = plain blake3 hash of the body) still load at runtime
//! for compatibility, so already-exported unobfuscated games keep
//! running; only new exports are forced to be obfuscated. Either way
//! the tag is verified before decompression, so a truncated or tampered
//! payload is an error, never silently half-loaded.
//!
//! The obfuscation key is per export session, never a constant: the
//! studio generates one fresh random key per studio start (the CLI once
//! per invocation) and passes it to the export. The exporter patches
//! that key into a dedicated slot in the template copy, split into two
//! XOR shares (each additionally masked), so neither the key nor a
//! usable constant appears in the source or in the exe's strings; the
//! exported exe recovers the key from its own slot at startup. Two
//! exports from different sessions therefore have different keys and
//! different ciphertext even for the same game. Frames carrying a
//! session key set `FLAG_SESSION_KEY`; frames from the old
//! constant-key scheme (obfuscated without that flag) are rejected —
//! re-export to upgrade. Already-exported old games keep running: they
//! carry their own old template and payload together.
//!
//! Honesty note: the key material ships inside the exported exe (it
//! must, for the game to run offline with no external secret), so this
//! is obfuscation, not encryption against the person holding the exe.
//! It makes casually extracting the `.rbxl` (strings/unzip) fail, and a
//! key lifted from one export does not open another session's export,
//! but a determined reverse-engineer can recover the key from the slot
//! or from memory. It cannot do more while the game must run offline.

use crate::{Payload, PlaceEntry, StandaloneManifest};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

const MAGIC: &[u8; 8] = b"RUSTDLN1";
const FLAG_OBFUSCATED: u8 = 1;
/// The payload was obfuscated with a per-session key patched into the
/// template's key slot (see module docs). Obfuscated frames without
/// this flag are the retired constant-key scheme and are rejected.
const FLAG_SESSION_KEY: u8 = 2;
const HEADER_LEN: usize = 8 + 1 + 16 + 32 + 8;
const FOOTER_LEN: usize = 8 + 8;
/// Decompressed payload ceiling; a real export is far below this, and the
/// cap keeps a crafted frame from expanding without bound.
const MAX_INNER_LEN: u64 = 2 << 30;

/// A per-session payload obfuscation key. Generated fresh by the studio
/// once per start (CLI: once per invocation), patched into the exported
/// exe's key slot in split form, and recovered from that slot at
/// runtime. Never persisted and never a constant.
#[derive(Clone, PartialEq, Eq)]
pub struct PayloadKey([u8; 32]);

impl std::fmt::Debug for PayloadKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PayloadKey(<redacted>)")
    }
}

impl PayloadKey {
    /// A fresh random key from the operating system's entropy source.
    pub fn generate() -> PayloadKey {
        let mut key = [0u8; 32];
        random_bytes(&mut key);
        PayloadKey(key)
    }

    /// A key from raw bytes (tests, and embedding a caller-managed key).
    pub fn from_bytes(bytes: [u8; 32]) -> PayloadKey {
        PayloadKey(bytes)
    }
}

/// Fills `out` from the OS entropy source (`/dev/urandom` on Unix,
/// `RtlGenRandom` on Windows). The hash fallback only runs if the OS
/// source is unavailable; it mixes time, pid, a counter and an address
/// so keys/nonces still differ between sessions and exports.
pub(crate) fn random_bytes(out: &mut [u8]) {
    #[cfg(unix)]
    {
        use std::io::Read as _;
        if let Ok(mut file) = std::fs::File::open("/dev/urandom") {
            if file.read_exact(out).is_ok() {
                return;
            }
        }
    }
    #[cfg(windows)]
    {
        #[link(name = "advapi32")]
        extern "system" {
            fn SystemFunction036(buffer: *mut u8, length: u32) -> u8;
        }
        // RtlGenRandom; BOOLEAN nonzero on success.
        let ok = unsafe { SystemFunction036(out.as_mut_ptr(), out.len() as u32) };
        if ok != 0 {
            return;
        }
    }
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut filled = 0;
    while filled < out.len() {
        let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"rustudio-standalone entropy fallback");
        hasher.update(&nanos.to_le_bytes());
        hasher.update(&std::process::id().to_le_bytes());
        hasher.update(&counter.to_le_bytes());
        hasher.update(&(out.as_ptr() as usize).to_le_bytes());
        let hash = hasher.finalize();
        let take = (out.len() - filled).min(32);
        out[filled..filled + take].copy_from_slice(&hash.as_bytes()[..take]);
        filled += take;
    }
}

// ------------------------------------------------------------- key slot
//
// Every template binary carries one slot: a 32-byte marker followed by
// two 32-byte shares. The exporter patches the shares in the template
// copy; the running standalone reads its own slot from memory. The
// marker is built from XOR-masked bytes at runtime so the only plain
// copy in the binary is the slot itself.

const MARKER_LEN: usize = 32;
const SLOT_LEN: usize = MARKER_LEN + 64;
/// Non-zero tail stored immediately after the shares, inside the same
/// static. A wasm linker may trim trailing zero bytes from the final
/// data segment (linear memory is zero-initialized anyway), which
/// would leave the marker in the file with the patchable shares
/// missing and the following section bytes where the exporter would
/// write; the sentinel keeps the zero shares interior to the segment
/// and lets the Web exporter prove the 64 bytes it patches are really
/// the shares. Native templates built before the sentinel have no
/// tail and still patch through the generic finder (ELF/Mach-O
/// `.rodata` is file-backed, zeros included).
const SENTINEL_LEN: usize = 16;
const SENTINEL: [u8; SENTINEL_LEN] = *b"KEY-SLOT-END-V2!";
const SLOT_WITH_SENTINEL_LEN: usize = SLOT_LEN + SENTINEL_LEN;
/// The slot marker, each byte XORed with 0x5a.
const MARKER_XOR: [u8; MARKER_LEN] = [
    8, 15, 9, 14, 15, 30, 19, 21, 119, 9, 14, 27, 20, 30, 27, 22, 21, 20, 31, 119, 17, 31, 3,
    119, 9, 22, 21, 14, 119, 12, 104, 123,
];

const fn marker_const() -> [u8; MARKER_LEN] {
    let mut marker = [0u8; MARKER_LEN];
    let mut i = 0;
    while i < MARKER_LEN {
        marker[i] = MARKER_XOR[i] ^ 0x5a;
        i += 1;
    }
    marker
}

fn marker() -> [u8; MARKER_LEN] {
    // black_box keeps the compiler from materializing a second plain
    // copy of the marker in .rodata beside the slot.
    let masked = std::hint::black_box(MARKER_XOR);
    let mut marker = [0u8; MARKER_LEN];
    for (dst, src) in marker.iter_mut().zip(masked) {
        *dst = src ^ 0x5a;
    }
    marker
}

const fn slot_init() -> [u8; SLOT_WITH_SENTINEL_LEN] {
    let marker = marker_const();
    let mut slot = [0u8; SLOT_WITH_SENTINEL_LEN];
    let mut i = 0;
    while i < MARKER_LEN {
        slot[i] = marker[i];
        i += 1;
    }
    let mut i = 0;
    while i < SENTINEL_LEN {
        slot[SLOT_LEN + i] = SENTINEL[i];
        i += 1;
    }
    slot
}

/// The key slot as it sits in every binary linking this crate. In a
/// template the shares are zero; the exporter patches them in the
/// exported copy, and the standalone recovers its session key from
/// them. `#[used]` plus the volatile reads in [`own_slot_key`] and
/// [`unpatched_key_slot`] keep the linker and optimizer from dropping
/// or constant-folding it — but only once some reachable code
/// references this crate at all: an unreferenced dependency's archive
/// members are never pulled in, `#[used]` or not, which is how the
/// Web template shipped without a slot (its entry point never called
/// into this crate). Template entry points must anchor the slot, as
/// `rustudio-web` does.
#[used]
static KEY_SLOT: [u8; SLOT_WITH_SENTINEL_LEN] = slot_init();

/// This binary's key slot bytes (marker + shares, without the
/// sentinel tail), read volatilely from the linked-in static. In the
/// studio and in a template the shares are zero, hence the name; in
/// an exported standalone they are the patched shares. For building
/// test templates, and as the anchor a template entry point calls so
/// the slot (and this crate) cannot be dead-code-eliminated out of
/// the template binary.
pub fn unpatched_key_slot() -> [u8; SLOT_LEN] {
    let slot = unsafe { std::ptr::read_volatile(&KEY_SLOT) };
    let slot = std::hint::black_box(slot);
    slot[..SLOT_LEN].try_into().unwrap()
}

/// The unpatched slot including its sentinel tail, as a current
/// template binary carries it. For building test templates.
pub(crate) fn unpatched_key_slot_with_sentinel() -> [u8; SLOT_WITH_SENTINEL_LEN] {
    slot_init()
}

/// Mask pad for share `index`, derived from the marker so a stored
/// share is not itself a usable key half at rest in the file.
fn share_pad(index: u8) -> [u8; 32] {
    let mut input = Vec::with_capacity(MARKER_LEN + 1);
    input.extend_from_slice(&marker());
    input.push(index);
    *blake3::hash(&input).as_bytes()
}

/// Encodes `key` as the two stored shares: a fresh random share A and
/// B = A xor key, each masked with its pad. Neither stored share, nor
/// their plain XOR, is the key.
fn encode_shares(key: &PayloadKey) -> ([u8; 32], [u8; 32]) {
    let mut a = [0u8; 32];
    random_bytes(&mut a);
    let pad_a = share_pad(0);
    let pad_b = share_pad(1);
    let mut stored_a = [0u8; 32];
    let mut stored_b = [0u8; 32];
    for i in 0..32 {
        stored_a[i] = a[i] ^ pad_a[i];
        stored_b[i] = (a[i] ^ key.0[i]) ^ pad_b[i];
    }
    (stored_a, stored_b)
}

fn decode_shares(stored_a: &[u8], stored_b: &[u8]) -> Option<PayloadKey> {
    if stored_a.len() != 32 || stored_b.len() != 32 {
        return None;
    }
    if stored_a.iter().chain(stored_b).all(|byte| *byte == 0) {
        return None; // unpatched slot
    }
    let pad_a = share_pad(0);
    let pad_b = share_pad(1);
    let mut key = [0u8; 32];
    for i in 0..32 {
        key[i] = (stored_a[i] ^ pad_a[i]) ^ (stored_b[i] ^ pad_b[i]);
    }
    Some(PayloadKey(key))
}

/// Byte offsets of every key-slot marker in `bytes` with room for both
/// shares after it.
fn slot_offsets(bytes: &[u8]) -> Vec<usize> {
    let marker = marker();
    if bytes.len() < SLOT_LEN {
        return Vec::new();
    }
    bytes
        .windows(MARKER_LEN)
        .enumerate()
        .filter(|(offset, window)| *window == marker && offset + SLOT_LEN <= bytes.len())
        .map(|(offset, _)| offset)
        .collect()
}

/// Candidate keys from every slot found in `bytes` (the payload MAC
/// decides which, if any, is the right one).
fn slot_key_candidates(bytes: &[u8]) -> Vec<PayloadKey> {
    slot_offsets(bytes)
        .into_iter()
        .filter_map(|offset| {
            decode_shares(
                &bytes[offset + MARKER_LEN..offset + MARKER_LEN + 32],
                &bytes[offset + MARKER_LEN + 32..offset + SLOT_LEN],
            )
        })
        .collect()
}

/// Patches `key` into the slots at `offsets` (see
/// [`patch_payload_key_slot`] for the unpatched/re-patch rule).
fn patch_slot_offsets(exe: &mut [u8], offsets: &[usize], key: &PayloadKey) {
    let unpatched: Vec<usize> = offsets
        .iter()
        .copied()
        .filter(|offset| {
            exe[offset + MARKER_LEN..offset + SLOT_LEN]
                .iter()
                .all(|byte| *byte == 0)
        })
        .collect();
    let targets: &[usize] = if unpatched.is_empty() {
        offsets
    } else {
        &unpatched
    };
    for &offset in targets {
        let (stored_a, stored_b) = encode_shares(key);
        exe[offset + MARKER_LEN..offset + MARKER_LEN + 32].copy_from_slice(&stored_a);
        exe[offset + MARKER_LEN + 32..offset + SLOT_LEN].copy_from_slice(&stored_b);
    }
}

const NO_SLOT_ERROR: &str = "template has no payload key slot (built before per-session keys); \
     rebuild the template (obfuscation is mandatory, there is no \
     unobfuscated export)";

/// Patches `key` (split and masked) into every key slot inside a
/// template copy. Normally there is exactly one slot, but a universal
/// Mac binary carries one per architecture slice and an Android
/// template one per ABI `.so`; every slice must recover the same
/// session key, so all unpatched slots are patched with the same key
/// (fresh random shares each). When no unpatched slot remains, every
/// already-patched slot is re-patched (re-exporting over a previous
/// standalone). No slot at all (a template built before session keys)
/// is an error rather than a plain export. This generic finder also
/// accepts pre-sentinel native templates; Web templates go through
/// [`patch_payload_key_slot_in_wasm`].
pub fn patch_payload_key_slot(exe: &mut [u8], key: &PayloadKey) -> Result<(), String> {
    let offsets = slot_offsets(exe);
    if offsets.is_empty() {
        return Err(NO_SLOT_ERROR.to_string());
    }
    patch_slot_offsets(exe, &offsets, key);
    Ok(())
}

/// [`patch_payload_key_slot`] for a wasm template: only slots whose
/// sentinel tail follows the shares are patched. A marker without
/// the sentinel means the zero shares may have been trimmed from the
/// data segment (or the template predates the sentinel), so the 64
/// bytes after the marker are not provably the shares and writing
/// them could corrupt the module; that is a rebuild-the-template
/// error, never a best-effort patch.
pub(crate) fn patch_payload_key_slot_in_wasm(
    wasm: &mut [u8],
    key: &PayloadKey,
) -> Result<(), String> {
    let offsets = slot_offsets(wasm);
    if offsets.is_empty() {
        return Err(NO_SLOT_ERROR.to_string());
    }
    let validated: Vec<usize> = offsets
        .into_iter()
        .filter(|offset| {
            wasm.get(offset + SLOT_LEN..offset + SLOT_WITH_SENTINEL_LEN)
                == Some(SENTINEL.as_slice())
        })
        .collect();
    if validated.is_empty() {
        return Err(
            "Web template key slot has no sentinel tail (built before the \
             sentinel, or its zero shares were trimmed from the wasm data \
             segment); rebuild the template with tools/standalone/build-web.sh \
             (obfuscation is mandatory, there is no unobfuscated export)"
                .to_string(),
        );
    }
    patch_slot_offsets(wasm, &validated, key);
    Ok(())
}

/// Whether `bytes` carries a key-slot marker at all. The Android
/// exporter uses this to tell the native lib that must carry the
/// slot from helper libs (e.g. `libc++_shared.so`) that never will.
pub(crate) fn has_key_slot_marker(bytes: &[u8]) -> bool {
    !slot_offsets(bytes).is_empty()
}

/// The session key patched into this process's own binary, if any. The
/// volatile read is load-bearing: the slot's file bytes are patched
/// after linking, so the optimizer must not fold the linked-in zero
/// shares into a constant.
fn own_slot_key() -> Option<PayloadKey> {
    let slot = unsafe { std::ptr::read_volatile(&KEY_SLOT) };
    let slot = std::hint::black_box(slot);
    decode_shares(
        &slot[MARKER_LEN..MARKER_LEN + 32],
        &slot[MARKER_LEN + 32..SLOT_LEN],
    )
}

fn keystream_xor(data: &mut [u8], nonce: &[u8; 16], key: &PayloadKey) {
    for (i, chunk) in data.chunks_mut(32).enumerate() {
        let mut input = Vec::with_capacity(16 + 8);
        input.extend_from_slice(nonce);
        input.extend_from_slice(&(i as u64).to_le_bytes());
        let block = blake3::keyed_hash(&key.0, &input);
        for (byte, key_byte) in chunk.iter_mut().zip(block.as_bytes()) {
            *byte ^= key_byte;
        }
    }
}

fn tag_for(key: Option<&PayloadKey>, nonce: &[u8; 16], body: &[u8]) -> [u8; 32] {
    match key {
        Some(key) => {
            let mut input = Vec::with_capacity(16 + body.len());
            input.extend_from_slice(nonce);
            input.extend_from_slice(body);
            *blake3::keyed_hash(&key.0, &input).as_bytes()
        }
        None => *blake3::hash(body).as_bytes(),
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

/// Serializes, compresses and obfuscates a payload into the frame that
/// is appended to a template exe. Obfuscation is mandatory: `key` is
/// required and a profile claiming `obfuscate = false` is ignored (the
/// manifest written into the frame records the protections as on). The
/// frame alone cannot be opened without the key slot patched into the
/// exe it is appended to (see [`append_payload_to_exe`]).
pub fn pack_payload(payload: &Payload, key: Option<&PayloadKey>) -> Result<Vec<u8>, String> {
    let key = key.ok_or_else(|| {
        "payload obfuscation is mandatory and needs a session key".to_string()
    })?;
    let mut payload = payload.clone();
    payload.manifest.profile.enforce_mandatory_protection();
    let payload = &payload;
    let inner = serialize_inner(payload)?;
    let mut encoder =
        flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
    encoder
        .write_all(&inner)
        .map_err(|e| format!("compressing payload: {e}"))?;
    let mut body = encoder
        .finish()
        .map_err(|e| format!("compressing payload: {e}"))?;

    let mut nonce = [0u8; 16];
    random_bytes(&mut nonce);
    keystream_xor(&mut body, &nonce, key);
    let flags = FLAG_OBFUSCATED | FLAG_SESSION_KEY;
    let tag = tag_for(Some(key), &nonce, &body);

    let frame_len = HEADER_LEN + body.len() + FOOTER_LEN;
    let mut frame = Vec::with_capacity(frame_len);
    frame.extend_from_slice(MAGIC);
    frame.push(flags);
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

/// Opens a frame whose key candidates are `keys` (empty for a plain
/// payload). The MAC decides which candidate, if any, opens it.
fn unpack_frame(frame: &[u8], keys: &[PayloadKey]) -> Result<Payload, String> {
    let flags = frame[8];
    if flags & !(FLAG_OBFUSCATED | FLAG_SESSION_KEY) != 0 {
        return Err(format!("payload has unknown flags {flags:#x}"));
    }
    let obfuscated = flags & FLAG_OBFUSCATED != 0;
    let session_key = flags & FLAG_SESSION_KEY != 0;
    if obfuscated && !session_key {
        return Err(
            "payload uses the retired constant-key obfuscation; re-export the standalone"
                .to_string(),
        );
    }
    if session_key && !obfuscated {
        return Err("payload frame flags are inconsistent".to_string());
    }
    let mut nonce = [0u8; 16];
    nonce.copy_from_slice(&frame[9..25]);
    let tag = &frame[25..57];
    let body_len = u64::from_le_bytes(frame[57..65].try_into().unwrap());
    let body_len =
        usize::try_from(body_len).map_err(|_| "payload body is too large".to_string())?;
    if HEADER_LEN + body_len + FOOTER_LEN != frame.len() {
        return Err("payload frame length does not add up".to_string());
    }
    let body = &frame[HEADER_LEN..HEADER_LEN + body_len];
    let mut body = if obfuscated {
        let key = keys
            .iter()
            .find(|key| tag_for(Some(key), &nonce, body).as_slice() == tag)
            .ok_or_else(|| {
                "payload integrity check failed (no key slot in this exe opens it;                  corrupt, tampered, or exported with a different session key)"
                    .to_string()
            })?;
        let mut body = body.to_vec();
        keystream_xor(&mut body, &nonce, key);
        body
    } else {
        // Legacy plain frame from an old export that used the removed
        // unobfuscated opt-out. Still loaded for compatibility (the
        // game keeps running); pack_payload never writes one anymore.
        if tag_for(None, &nonce, body).as_slice() != tag {
            return Err("payload integrity check failed (corrupt or tampered)".to_string());
        }
        body.to_vec()
    };
    let mut decoder = flate2::read::ZlibDecoder::new(&body[..]).take(MAX_INNER_LEN + 1);
    let mut inner = Vec::new();
    decoder
        .read_to_end(&mut inner)
        .map_err(|e| format!("decompressing payload: {e}"))?;
    if inner.len() as u64 > MAX_INNER_LEN {
        return Err("payload decompresses beyond the size ceiling".to_string());
    }
    body.clear();
    deserialize_inner(&inner)
}

/// Inverse of [`pack_payload`]. Accepts a whole exe with the frame
/// appended (the session key is recovered from the key slot patched
/// into the exe bytes) or a bare legacy plain frame from an old
/// unobfuscated export (still loaded for compatibility). A bare
/// obfuscated frame has no key slot and cannot be opened.
pub fn unpack_payload(bytes: &[u8]) -> Result<Payload, String> {
    let start = frame_start(bytes).ok_or_else(|| "no standalone payload found".to_string())?;
    let keys = slot_key_candidates(&bytes[..start]);
    unpack_frame(&bytes[start..], &keys)
}

/// Opens a bare payload frame whose session key slot lives in separate
/// `carrier` bytes. This is the Web/Android shape: a wasm module
/// cannot carry an appended frame (trailing bytes fail validation)
/// and an APK keeps the frame as an asset, so the frame travels
/// beside the binary that carries the patched key slot (the `.wasm`
/// bytes / the native `.so` bytes). The MAC still decides which slot
/// candidate, if any, opens the frame.
pub fn unpack_payload_frame_with_carrier(
    carrier: &[u8],
    frame: &[u8],
) -> Result<Payload, String> {
    let start = frame_start(frame).ok_or_else(|| "no standalone payload found".to_string())?;
    if start != 0 {
        return Err("payload frame has leading bytes".to_string());
    }
    let keys = slot_key_candidates(carrier);
    unpack_frame(frame, &keys)
}

/// Bytes form of [`append_payload_to_exe`]: patches `key` into every
/// key slot in a copy of `carrier` (stripping any frame already
/// appended) and appends the packed payload frame. Used for the Mac
/// `.app` executable (Mach-O overlay) and by tests; Web/Android patch
/// the slot and ship the frame separately instead.
pub fn embed_payload_in_carrier_bytes(
    carrier: &[u8],
    payload: &Payload,
    key: &PayloadKey,
) -> Result<Vec<u8>, String> {
    let mut exe = carrier.to_vec();
    if let Some(start) = frame_start(&exe) {
        exe.truncate(start);
    }
    patch_payload_key_slot(&mut exe, key)?;
    exe.extend_from_slice(&pack_payload(payload, Some(key))?);
    Ok(exe)
}

/// Copies the template executable to `out` with the payload appended. A
/// payload already appended to the template is stripped first, so
/// re-exporting over a previous standalone replaces it. Obfuscation is
/// mandatory, so the session `key` is required and is patched (split
/// and masked) into the template copy's key slot; a template without a
/// slot is an error. The template's file permissions (the executable
/// bit) carry over on Unix.
pub fn append_payload_to_exe(
    template: &Path,
    out: &Path,
    payload: &Payload,
    key: Option<&PayloadKey>,
) -> Result<(), String> {
    let mut exe = std::fs::read(template)
        .map_err(|e| format!("reading template {}: {e}", template.display()))?;
    if let Some(start) = frame_start(&exe) {
        exe.truncate(start);
    }
    let key = key.ok_or_else(|| {
        "payload obfuscation is mandatory and needs a session key".to_string()
    })?;
    patch_payload_key_slot(&mut exe, key)?;
    exe.extend_from_slice(&pack_payload(payload, Some(key))?);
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
/// is an error. An obfuscated payload's key is recovered from the key
/// slot patched into that file.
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
    if frame[8] & FLAG_SESSION_KEY != 0 {
        // The key slot lives somewhere in the template part of the
        // file; scan it (only this path reads the whole exe).
        let bytes = std::fs::read(path)
            .map_err(|e| format!("reading {}: {e}", path.display()))?;
        return unpack_payload(&bytes).map(Some);
    }
    unpack_frame(&frame, &[]).map(Some)
}

/// [`read_payload_from_exe`] on the running executable: how a standalone
/// finds its own game at startup. The session key comes from this
/// process's own patched key slot, so the exe file is not scanned.
/// `None` for the studio and for a bare template run directly.
pub fn read_payload_from_current_exe() -> Result<Option<Payload>, String> {
    let exe = std::env::current_exe().map_err(|e| format!("locating own exe: {e}"))?;
    let mut file = std::fs::File::open(&exe)
        .map_err(|e| format!("opening {}: {e}", exe.display()))?;
    let len = file
        .metadata()
        .map_err(|e| format!("reading {}: {e}", exe.display()))?
        .len();
    if len < (HEADER_LEN + FOOTER_LEN) as u64 {
        return Ok(None);
    }
    let mut footer = [0u8; FOOTER_LEN];
    file.seek(SeekFrom::Start(len - FOOTER_LEN as u64))
        .and_then(|_| file.read_exact(&mut footer))
        .map_err(|e| format!("reading {}: {e}", exe.display()))?;
    if &footer[8..] != MAGIC {
        return Ok(None);
    }
    let frame_len = u64::from_le_bytes(footer[..8].try_into().unwrap());
    if frame_len < (HEADER_LEN + FOOTER_LEN) as u64 || frame_len > len {
        return Err(format!("{}: payload frame length is impossible", exe.display()));
    }
    let mut frame = vec![0u8; frame_len as usize];
    file.seek(SeekFrom::Start(len - frame_len))
        .and_then(|_| file.read_exact(&mut frame))
        .map_err(|e| format!("reading {}: {e}", exe.display()))?;
    if &frame[..8] != MAGIC {
        return Err(format!("{}: payload frame is corrupt", exe.display()));
    }
    let keys: Vec<PayloadKey> = own_slot_key().into_iter().collect();
    unpack_frame(&frame, &keys).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ExportProfile, PlaceEntry};

    /// Hand-builds a legacy plain (unobfuscated) frame exactly as an old
    /// export with the removed opt-out wrote it, to pin the runtime
    /// compatibility decision: old plain frames still load, new packing
    /// never produces one.
    fn legacy_plain_frame(payload: &Payload) -> Vec<u8> {
        let inner = serialize_inner(payload).unwrap();
        let mut encoder =
            flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
        encoder.write_all(&inner).unwrap();
        let body = encoder.finish().unwrap();
        let nonce = [0u8; 16];
        let tag = tag_for(None, &nonce, &body);
        let frame_len = HEADER_LEN + body.len() + FOOTER_LEN;
        let mut frame = Vec::with_capacity(frame_len);
        frame.extend_from_slice(MAGIC);
        frame.push(0); // no FLAG_OBFUSCATED: the old opt-out
        frame.extend_from_slice(&nonce);
        frame.extend_from_slice(&tag);
        frame.extend_from_slice(&(body.len() as u64).to_le_bytes());
        frame.extend_from_slice(&body);
        frame.extend_from_slice(&(frame_len as u64).to_le_bytes());
        frame.extend_from_slice(MAGIC);
        frame
    }

    #[test]
    fn legacy_plain_frame_still_loads() {
        let entry = PlaceEntry {
            place_id: 7,
            file_name: "7.rbxl".to_string(),
        };
        let mut profile = ExportProfile::default();
        profile.embed_places = false;
        profile.bytecode_scripts = false;
        profile.obfuscate = false;
        let payload = Payload {
            manifest: StandaloneManifest {
                version: 1,
                profile,
                places: vec![entry.clone()],
                main_place_id: 7,
                play_offline_only: false,
                connect_greyed: false,
            },
            places: vec![(entry, b"old rbxl".to_vec())],
            assets: Vec::new(),
            contents: Vec::new(),
            icon: None,
        };
        let frame = legacy_plain_frame(&payload);
        let loaded = unpack_payload(&frame).unwrap();
        assert_eq!(loaded.places.len(), 1);
        assert_eq!(loaded.manifest.main_place_id, 7);
        // The manifest's stored opt-outs are forced on in memory; the
        // runtime does not key old places/ loading off them.
        let p = &loaded.manifest.profile;
        assert!(p.embed_places && p.bytecode_scripts && p.obfuscate);
        // A tampered legacy frame is still rejected.
        let mut tampered = frame.clone();
        let mid = tampered.len() / 2;
        tampered[mid] ^= 0xff;
        assert!(unpack_payload(&tampered).is_err());
    }

    #[test]
    fn wasm_slot_patch_requires_sentinel() {
        let key = PayloadKey::from_bytes([9u8; 32]);

        // Current template shape: marker + zero shares + sentinel.
        // The wasm patcher patches the shares and leaves the marker
        // and sentinel untouched, and the patched carrier opens a
        // frame packed with the same key.
        let mut wasm = b"\0asm\x01\0\0\0".to_vec();
        wasm.extend_from_slice(&unpatched_key_slot_with_sentinel());
        wasm.extend_from_slice(b"trailing-section-bytes");
        patch_payload_key_slot_in_wasm(&mut wasm, &key).unwrap();
        let offset = slot_offsets(&wasm)[0];
        assert_eq!(&wasm[offset..offset + MARKER_LEN], marker().as_slice());
        assert_eq!(
            &wasm[offset + SLOT_LEN..offset + SLOT_WITH_SENTINEL_LEN],
            SENTINEL.as_slice()
        );
        assert!(wasm[offset + MARKER_LEN..offset + SLOT_LEN]
            .iter()
            .any(|byte| *byte != 0));
        assert!(has_key_slot_marker(&wasm));

        // Pre-sentinel slot (marker + shares, then other bytes): the
        // generic native finder still patches it, the wasm finder
        // refuses rather than writing into unproven bytes.
        let mut old = b"\0asm\x01\0\0\0".to_vec();
        old.extend_from_slice(&unpatched_key_slot());
        old.extend_from_slice(b"trailing-section-bytes");
        let err = patch_payload_key_slot_in_wasm(&mut old.clone(), &key).unwrap_err();
        assert!(err.contains("sentinel"), "{err}");
        patch_payload_key_slot(&mut old, &key).unwrap();

        // No slot at all: the original rebuild-the-template error.
        let mut bare = b"\0asm\x01\0\0\0".to_vec();
        let err = patch_payload_key_slot_in_wasm(&mut bare, &key).unwrap_err();
        assert!(err.contains("no payload key slot"), "{err}");
        assert!(!has_key_slot_marker(&bare));
    }

    #[test]
    fn linked_in_slot_is_unpatched_with_sentinel() {
        // The slot this test binary links carries the marker and
        // zero shares; the anchor read returns exactly that, and the
        // full form ends with the sentinel.
        let slot = unpatched_key_slot();
        assert_eq!(&slot[..MARKER_LEN], marker().as_slice());
        assert!(slot[MARKER_LEN..].iter().all(|byte| *byte == 0));
        let full = unpatched_key_slot_with_sentinel();
        assert_eq!(&full[..SLOT_LEN], slot.as_slice());
        assert_eq!(&full[SLOT_LEN..], SENTINEL.as_slice());
    }
}
