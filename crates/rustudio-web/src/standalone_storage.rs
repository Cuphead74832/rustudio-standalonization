//! Web standalone runtime glue: payload access + IndexedDB
//! persistence for DataStore savefiles and the standalone Config.
//!
//! A Web export is one `.html` file: the page embeds the wasm player
//! and the payload frame base64, patches nothing at runtime, and
//! hands both byte arrays to the runtime as
//! `window.__RUSTUDIO_STANDALONE_WASM__` /
//! `window.__RUSTUDIO_STANDALONE_PAYLOAD__` before starting it (see
//! `rustudio-standalone`'s `platforms` module). [`standalone_payload`]
//! opens that frame against the key slot patched into the wasm.
//!
//! Persistence: a browser tab has no filesystem, so DataStore
//! savefiles (`universe-<id>.json`, …) and `config.json` live in
//! IndexedDB instead. [`IndexedDbStorage`] implements the standalone
//! crate's synchronous [`StandaloneStorage`] trait over an in-memory
//! cache: [`IndexedDbStorage::preload`] loads every key once at
//! startup, reads/writes hit the cache, and each write is flushed to
//! IndexedDB asynchronously (fire-and-forget with error logging; the
//! cache is the session's source of truth). The standalone shell
//! (`standalone_app`) wires this into the engine's DataStore storage
//! callbacks and the Config; `main` boots that shell whenever
//! [`standalone_payload`] is present.

use rustudio_standalone::{
    unpatched_key_slot, unpack_payload_frame_with_carrier, MemoryStorage, Payload,
    StandaloneStorage, WEB_PAYLOAD_GLOBAL, WEB_WASM_GLOBAL,
};
use wasm_bindgen::prelude::*;

/// Anchors the payload key slot into the wasm template. The exporter
/// patches the per-session key into a slot static inside
/// `rustudio-standalone`; if no reachable code references that crate,
/// the linker never pulls its archive members in and the template
/// ships without a slot at all (`#[used]` on the static cannot help
/// a crate that is not linked), which is exactly how the Web
/// template broke. `main` calls the wasm-bindgen export below on
/// every boot, which also makes it a root for bindgen's GC; the
/// volatile read inside `unpatched_key_slot` plus `black_box` keep
/// the slot bytes themselves from being optimized away or
/// constant-folded. Returns the slot marker's first byte.
pub fn key_slot_anchor() -> u8 {
    let slot = std::hint::black_box(unpatched_key_slot());
    slot[0]
}

/// Exported form of [`key_slot_anchor`]: a wasm-bindgen export is a
/// GC root through the bindgen rewrite, so the slot survives even
/// if the `main` call is ever refactored away. The glue exporting
/// one extra function is harmless; `tools/standalone/build-web.sh`
/// checks it (and the slot bytes) in the built template.
#[wasm_bindgen]
pub fn rustudio_standalone_key_slot_anchor() -> u8 {
    key_slot_anchor()
}

/// The payload of the Web standalone this page was exported as, or
/// `None` when the page is the plain web editor (no embedded game).
pub fn standalone_payload() -> Option<Result<Payload, String>> {
    let window = web_sys::window()?;
    let wasm = js_sys::Reflect::get(&window, &JsValue::from_str(WEB_WASM_GLOBAL)).ok()?;
    let frame = js_sys::Reflect::get(&window, &JsValue::from_str(WEB_PAYLOAD_GLOBAL)).ok()?;
    if wasm.is_undefined() || frame.is_undefined() {
        return None;
    }
    let wasm = js_sys::Uint8Array::from(wasm).to_vec();
    let frame = js_sys::Uint8Array::from(frame).to_vec();
    Some(unpack_payload_frame_with_carrier(&wasm, &frame))
}

/// IndexedDB database name for one game's standalone storage, so two
/// exported games served from the same origin keep separate
/// DataStores/configs.
pub fn storage_db_name(game_id: u64, game_name: &str) -> String {
    let slug: String = game_name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    format!("rustudio-standalone-{game_id}-{slug}")
}

/// The IndexedDB JS bridge, evaluated once at first use. It is
/// deliberately not `#[wasm_bindgen(inline_js)]`: that emits a
/// `snippets/` import in the glue, which cannot resolve when a Web
/// standalone boots its glue from a Blob URL inside one .html file.
const IDB_JS: &str = r#"
window.__rustudio_idb = (() => {
  function openDb(name) {
    return new Promise((resolve, reject) => {
      const req = indexedDB.open(name, 1);
      req.onupgradeneeded = () => req.result.createObjectStore("kv");
      req.onsuccess = () => resolve(req.result);
      req.onerror = () => reject(req.error);
    });
  }
  return {
    async loadAll(name) {
      const db = await openDb(name);
      return new Promise((resolve, reject) => {
        const out = [];
        const cursor = db.transaction("kv", "readonly").objectStore("kv").openCursor();
        cursor.onsuccess = () => {
          const c = cursor.result;
          if (c) { out.push([c.key, c.value]); c.continue(); }
          else resolve(out);
        };
        cursor.onerror = () => reject(cursor.error);
      });
    },
    async put(name, key, value) {
      const db = await openDb(name);
      return new Promise((resolve, reject) => {
        const tx = db.transaction("kv", "readwrite");
        tx.objectStore("kv").put(value, key);
        tx.oncomplete = () => resolve();
        tx.onerror = () => reject(tx.error);
      });
    },
    async delete(name, key) {
      const db = await openDb(name);
      return new Promise((resolve, reject) => {
        const tx = db.transaction("kv", "readwrite");
        tx.objectStore("kv").delete(key);
        tx.oncomplete = () => resolve();
        tx.onerror = () => reject(tx.error);
      });
    },
  };
})();
"#;

fn idb() -> Result<JsValue, String> {
    let window = web_sys::window().ok_or("no window")?;
    let existing =
        js_sys::Reflect::get(&window, &JsValue::from_str("__rustudio_idb")).unwrap_or_default();
    if existing.is_undefined() {
        js_sys::eval(IDB_JS).map_err(|e| format!("IndexedDB bridge eval failed: {e:?}"))?;
    }
    js_sys::Reflect::get(&window, &JsValue::from_str("__rustudio_idb"))
        .map_err(|e| format!("IndexedDB bridge missing: {e:?}"))
}

async fn idb_call(method: &str, args: &[JsValue]) -> Result<JsValue, String> {
    let bridge = idb()?;
    let function = js_sys::Reflect::get(&bridge, &JsValue::from_str(method))
        .map_err(|e| format!("IndexedDB bridge.{method} missing: {e:?}"))?;
    let function: js_sys::Function = function
        .dyn_into()
        .map_err(|_| format!("IndexedDB bridge.{method} is not a function"))?;
    let args_array = js_sys::Array::new();
    for arg in args {
        args_array.push(arg);
    }
    let promise = function
        .apply(&bridge, &args_array)
        .map_err(|e| format!("IndexedDB {method} call failed: {e:?}"))?;
    wasm_bindgen_futures::JsFuture::from(js_sys::Promise::from(promise))
        .await
        .map_err(|e| format!("IndexedDB {method} failed: {e:?}"))
}

async fn idb_load_all(name: &str) -> Result<JsValue, String> {
    idb_call("loadAll", &[JsValue::from_str(name)]).await
}

async fn idb_put(name: &str, key: &str, value: &js_sys::Uint8Array) -> Result<(), String> {
    idb_call(
        "put",
        &[
            JsValue::from_str(name),
            JsValue::from_str(key),
            value.clone().into(),
        ],
    )
    .await
    .map(|_| ())
}

async fn idb_delete(name: &str, key: &str) -> Result<(), String> {
    idb_call("delete", &[JsValue::from_str(name), JsValue::from_str(key)])
        .await
        .map(|_| ())
}

/// [`StandaloneStorage`] backed by IndexedDB (see module docs).
pub struct IndexedDbStorage {
    db_name: String,
    cache: MemoryStorage,
}

impl IndexedDbStorage {
    /// Opens (creating if needed) the game's IndexedDB database and
    /// preloads every key into the synchronous cache. Call once at
    /// standalone startup, before the engine reads DataStores/config.
    pub async fn preload(db_name: &str) -> Result<Self, String> {
        let entries = idb_load_all(db_name).await?;
        let mut loaded = Vec::new();
        for pair in js_sys::Array::from(&entries).iter() {
            let pair = js_sys::Array::from(&pair);
            if let (Some(key), value) = (pair.get(0).as_string(), pair.get(1)) {
                loaded.push((key, js_sys::Uint8Array::from(value).to_vec()));
            }
        }
        Ok(IndexedDbStorage {
            db_name: db_name.to_string(),
            cache: MemoryStorage::from_entries(loaded),
        })
    }
}

impl StandaloneStorage for IndexedDbStorage {
    fn load(&self, key: &str) -> Option<Vec<u8>> {
        self.cache.load(key)
    }

    fn save(&self, key: &str, bytes: &[u8]) {
        self.cache.save(key, bytes);
        let db_name = self.db_name.clone();
        let key = key.to_string();
        let value = js_sys::Uint8Array::from(bytes);
        wasm_bindgen_futures::spawn_local(async move {
            if let Err(e) = idb_put(&db_name, &key, &value).await {
                log::warn!("standalone storage: IndexedDB put {key} failed: {e}");
            }
        });
    }

    fn remove(&self, key: &str) {
        self.cache.remove(key);
        let db_name = self.db_name.clone();
        let key = key.to_string();
        wasm_bindgen_futures::spawn_local(async move {
            if let Err(e) = idb_delete(&db_name, &key).await {
                log::warn!("standalone storage: IndexedDB delete {key} failed: {e}");
            }
        });
    }

    fn keys(&self) -> Vec<String> {
        self.cache.keys()
    }
}
