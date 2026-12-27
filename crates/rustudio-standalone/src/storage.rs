//! Storage abstraction for standalone runtime state that must
//! persist between runs: DataStore savefiles and the standalone
//! Config (identity etc.).
//!
//! On Windows/Linux/Mac/Android the runtime writes real files beside
//! the exe / in the app data dir. A Web standalone has no filesystem,
//! so the same key/value shape is backed by IndexedDB instead (see
//! `rustudio-web`'s `standalone_storage` module): keys are the
//! savefile/config names (`universe-<id>.json`, `config.json`, …),
//! values their bytes. The trait is synchronous over an in-memory
//! cache that the platform layer preloads at startup and flushes
//! asynchronously — the engine's DataStore code is synchronous, and
//! an async trait would infect every call site.

use std::collections::BTreeMap;
use std::sync::Mutex;

/// Synchronous key/value persistence for standalone state.
pub trait StandaloneStorage: Send + Sync {
    fn load(&self, key: &str) -> Option<Vec<u8>>;
    fn save(&self, key: &str, bytes: &[u8]);
    fn remove(&self, key: &str);
    fn keys(&self) -> Vec<String>;
}

/// In-memory storage: tests, and the cache half of the Web
/// IndexedDB bridge.
#[derive(Debug, Default)]
pub struct MemoryStorage {
    map: Mutex<BTreeMap<String, Vec<u8>>>,
}

impl MemoryStorage {
    pub fn new() -> Self {
        Self::default()
    }

    /// A storage preloaded with `entries` (the IndexedDB preload).
    pub fn from_entries(entries: impl IntoIterator<Item = (String, Vec<u8>)>) -> Self {
        MemoryStorage {
            map: Mutex::new(entries.into_iter().collect()),
        }
    }

    /// Every entry, for flushing the cache to durable storage.
    pub fn snapshot(&self) -> Vec<(String, Vec<u8>)> {
        self.map
            .lock()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }
}

impl StandaloneStorage for MemoryStorage {
    fn load(&self, key: &str) -> Option<Vec<u8>> {
        self.map.lock().unwrap().get(key).cloned()
    }

    fn save(&self, key: &str, bytes: &[u8]) {
        self.map
            .lock()
            .unwrap()
            .insert(key.to_string(), bytes.to_vec());
    }

    fn remove(&self, key: &str) {
        self.map.lock().unwrap().remove(key);
    }

    fn keys(&self) -> Vec<String> {
        self.map.lock().unwrap().keys().cloned().collect()
    }
}

/// Canonical storage keys, shared by every platform so a savefile
/// means the same thing in a folder export and in IndexedDB.
pub mod keys {
    /// The standalone Config (identity, display settings).
    pub const CONFIG: &str = "config.json";
    /// DataStore savefile for a universe (`universe-<game_id>.json`),
    /// matching the on-disk savefile naming the engine already uses.
    pub fn datastore_universe(game_id: u64) -> String {
        format!("universe-{game_id}.json")
    }
    /// DataStore savefile for one place (`place-<place_id>.json`).
    pub fn datastore_place(place_id: u64) -> String {
        format!("place-{place_id}.json")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_storage_roundtrip() {
        let storage = MemoryStorage::from_entries([("a".to_string(), vec![1])]);
        assert_eq!(storage.load("a"), Some(vec![1]));
        storage.save(keys::CONFIG, b"{}");
        storage.save(&keys::datastore_universe(7), b"{\"x\":1}");
        assert_eq!(storage.keys().len(), 3);
        storage.remove("a");
        assert_eq!(storage.load("a"), None);
        assert_eq!(storage.snapshot().len(), 2);
    }
}
