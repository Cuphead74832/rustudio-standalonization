//! Data options. Backend parity remains incomplete: see checks/parity/data.md.
//! Pages (DataStore*Pages, MemoryStoreHashMapPages) go through the shared
//! Pages implementation (crates/rustudio-engine/src/domains/pages.rs).
use crate::runtime::World;
use mlua::{Lua, MultiValue, Table, Value};
use rbx_dom_weak::types::Ref;
use std::collections::HashMap;

#[path = "data_budget.rs"]
mod budget;
#[path = "data_config.rs"]
mod config;
#[path = "data_local.rs"]
mod local;
#[path = "data_memory.rs"]
mod memory;
#[path = "data_memory_backend.rs"]
mod memory_backend;
#[path = "data_messaging.rs"]
mod messaging;
#[path = "data_store.rs"]
mod store;
pub use store::bind_context;
pub static LUA_METHODS: std::sync::LazyLock<Vec<(&'static str, &'static str)>> =
    std::sync::LazyLock::new(|| {
        let mut methods = memory::LUA_METHODS.to_vec();
        methods.extend_from_slice(messaging::LUA_METHODS);
        methods.extend_from_slice(config::LUA_METHODS);
        methods.extend_from_slice(store::LUA_METHODS);
        methods
    });

pub const METHODS: &[(&str, &str)] = &[
    ("GetRequestBudgetForRequestType", "DataStoreService"),
    ("SetRateLimitForRequestType", "DataStoreService"),
    ("GetMetadata", "DataStoreSetOptions"),
    ("SetMetadata", "DataStoreSetOptions"),
    ("GetMetadata", "DataStoreIncrementOptions"),
    ("SetMetadata", "DataStoreIncrementOptions"),
    ("SetExperimentalFeatures", "DataStoreOptions"),
];
pub const EVENTS: &[(&str, &str)] = &[("UpdateAvailable", "ConfigSnapshot")];
#[derive(Default)]
struct State {
    metadata: HashMap<Ref, Table>,
    properties: HashMap<Ref, Table>,
}
fn err(s: impl Into<String>) -> mlua::Error {
    mlua::Error::RuntimeError(s.into())
}
fn class(lua: &Lua, r: Ref) -> Option<String> {
    lua.app_data_ref::<World>()?
        .d()
        .class_of(r)
        .map(|s| s.to_string())
}
fn copy_table(lua: &Lua, input: Table, depth: usize) -> mlua::Result<Table> {
    if depth > 64 {
        return Err(err("Tables cannot be cyclic"));
    }
    let out = lua.create_table()?;
    for pair in input.pairs::<Value, Value>() {
        let (k, v) = pair?;
        let v = match v {
            Value::Table(t) => Value::Table(copy_table(lua, t, depth + 1)?),
            v => v,
        };
        out.raw_set(k, v)?;
    }
    Ok(out)
}
fn dictionary(v: Option<&Value>) -> mlua::Result<Table> {
    match v {
        Some(Value::Table(t)) => {
            for pair in t.clone().pairs::<Value, Value>() {
                if !matches!(pair?.0, Value::String(_)) {
                    return Err(err("Unable to cast Array to Dictionary"));
                }
            }
            Ok(t.clone())
        }
        v => Err(err(format!(
            "Unable to cast {} to Dictionary",
            match v {
                Some(Value::Integer(_) | Value::Number(_)) => "double",
                Some(Value::Boolean(_)) => "bool",
                Some(Value::String(_)) => "string",
                _ => "nil",
            }
        ))),
    }
}
pub fn call(
    lua: &Lua,
    name: &str,
    this: Ref,
    args: &MultiValue,
) -> Option<mlua::Result<MultiValue>> {
    let c = class(lua, this)?;
    if c == "DataStoreService" {
        if let Some(r) = budget::call(lua, name, args) {
            return Some(r);
        }
    }
    let options = matches!(
        c.as_str(),
        "DataStoreSetOptions" | "DataStoreIncrementOptions"
    );
    if options && matches!(name, "GetMetadata" | "SetMetadata") {
        return Some((|| {
            if name == "SetMetadata" {
                let t = copy_table(lua, dictionary(args.get(1))?, 0)?;
                lua.app_data_mut::<State>()
                    .unwrap()
                    .metadata
                    .insert(this, t);
                Ok(MultiValue::new())
            } else {
                let t = lua
                    .app_data_ref::<State>()
                    .unwrap()
                    .metadata
                    .get(&this)
                    .cloned();
                Ok(MultiValue::from_vec(vec![Value::Table(match t {
                    Some(t) => copy_table(lua, t, 0)?,
                    None => lua.create_table()?,
                })]))
            }
        })());
    }
    if c == "DataStoreOptions" && name == "SetExperimentalFeatures" {
        return Some(dictionary(args.get(1)).map(|_| MultiValue::new()));
    }
    None
}

pub fn prop_get(lua: &Lua, r: Ref, _class: &str, key: &str) -> mlua::Result<Option<Value>> {
    let props = lua
        .app_data_ref::<State>()
        .and_then(|s| s.properties.get(&r).cloned());
    if let Some(props) = props {
        let value: Value = props.raw_get(key)?;
        if !matches!(value, Value::Nil) {
            return Ok(Some(value));
        }
    }
    Ok(None)
}
pub fn newindex(_: &Lua, _: Ref, _: &str, _: &str, _: &Value) -> mlua::Result<bool> {
    Ok(false)
}
pub fn write_acts(_: &str, _: &str) -> bool {
    false
}
/// Universe of the place being played (0 for a local file), set by Play
/// before its runtimes install this domain.
pub static PLAY_UNIVERSE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// A scratch experience of your own where Play may write cloud data:
/// `RUSTUDIO_SCRATCH_UNIVERSE=<universe id>` (unset or 0: none).
pub fn scratch_universe() -> u64 {
    std::env::var("RUSTUDIO_SCRATCH_UNIVERSE")
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(0)
}

/// Where the local DataStore savefile lives, when the host pins it: the
/// offline project folder in the studio, the folder beside the exe in a
/// standalone (single-file or not). Setting it also forces local mode in
/// [`install`], so a standalone never touches the cloud wire. The file
/// itself is created lazily, only on the first actual write; loading or
/// reading never creates a blank savefile, and the savefile is never
/// bundled into an export.
static DATASTORE_SAVEFILE_DIR: std::sync::Mutex<Option<std::path::PathBuf>> =
    std::sync::Mutex::new(None);

pub fn set_datastore_savefile_dir(dir: Option<std::path::PathBuf>) {
    if let Ok(mut g) = DATASTORE_SAVEFILE_DIR.lock() {
        *g = dir;
    }
}

pub fn datastore_savefile_dir() -> Option<std::path::PathBuf> {
    // The studio/player pin the folder through
    // `crate::standalone::set_datastore_savefile_dir`; this domain's own
    // setter above is the same knob for direct callers. Either counts.
    DATASTORE_SAVEFILE_DIR
        .lock()
        .ok()
        .and_then(|g| g.clone())
        .or_else(crate::standalone::datastore_savefile_dir)
}

/// Serializes savefile writes (the write queue): concurrent DataStore
/// writes from several runtimes/threads take turns instead of racing
/// the same temporary file and corrupting or losing each other's data.
static DATASTORE_WRITE_QUEUE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Temporal DataStores for an unpublished place played in the studio:
/// the same JSON text a savefile would hold, kept in a process-global
/// map instead of on disk. It survives stopping and restarting Play
/// within the studio process and is gone when the studio closes, so the
/// next launch starts empty; nothing is ever written to disk. Keyed by
/// place identity ([`local_datastore_name`], resolved when a store is
/// actually read or written, since the document is not entered yet when
/// a runtime installs this domain), so two different unpublished places
/// open in one studio session never see each other's data.
static TEMPORAL_DATASTORES: std::sync::LazyLock<
    std::sync::Mutex<HashMap<String, String>>,
> = std::sync::LazyLock::new(Default::default);

fn temporal_datastore_load(key: &str) -> Option<String> {
    TEMPORAL_DATASTORES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(key)
        .cloned()
}

fn temporal_datastore_save(key: String, text: String) {
    TEMPORAL_DATASTORES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key, text);
}

/// Simulates closing the studio (the map dies with the process) so a
/// test can prove the next launch starts empty.
#[cfg(test)]
fn clear_temporal_datastores() {
    TEMPORAL_DATASTORES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}


/// Whether this Play keeps DataStores, MemoryStores and Messaging in memory.
/// A published place other than the scratch experience does, unless either:
/// - Studio Settings > rustudio > Use live DataStores (`RUSTUDIO_LIVE_DATA=1`), OR
/// - Experience Settings > Security > Enable Studio Access to API Services is on.
/// If Experience Settings explicitly disabled `studio_access_to_apis_allowed`
/// for this universe, live cloud calls stay disabled even if `live_data()` is on.
/// `RUSTUDIO_LOCAL_DATASTORE=1` (a test aid) always keeps everything in memory.
pub fn local_mode_for(universe: u64) -> bool {
    if std::env::var("RUSTUDIO_LOCAL_DATASTORE").as_deref() == Ok("1") {
        return true;
    }
    let api_allowed = rustudio_core::experience_security::studio_access_to_apis_allowed_for(universe);
    if api_allowed == Some(false) {
        return true;
    }
    universe != 0
        && universe != scratch_universe()
        && !rustudio_core::rustudio_settings::live_data()
        && api_allowed != Some(true)
}

#[cfg(test)]
thread_local! {
    static TEST_DATASTORE_DIR: std::cell::RefCell<Option<std::path::PathBuf>> = const { std::cell::RefCell::new(None) };
}

/// The savefile's name (`universe-<id>.json`, …) on disk.
fn local_datastore_name(lua: &Lua) -> String {
    let universe = PLAY_UNIVERSE.load(std::sync::atomic::Ordering::Relaxed);
    let (place_id, doc_path) = lua
        .app_data_ref::<World>()
        .and_then(|w| {
            let d = w.doc.as_ref()?;
            let pid = match d.prop(d.dom.root_ref(), "PlaceId") {
                Some(rbx_dom_weak::types::Variant::Int64(n)) if n > 0 => n as u64,
                Some(rbx_dom_weak::types::Variant::Int32(n)) if n > 0 => n as u64,
                _ => 0,
            };
            Some((pid, d.path.clone()))
        })
        .unwrap_or((0, None));

    if universe != 0 {
        format!("universe-{universe}.json")
    } else if place_id != 0 {
        format!("place-{place_id}.json")
    } else if let Some(path) = doc_path {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for b in path.to_string_lossy().as_bytes() {
            h ^= u64::from(*b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        format!("local-{h:016x}.json")
    } else {
        "scratch.json".to_string()
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn local_datastore_file(lua: &Lua) -> Option<std::path::PathBuf> {
    if std::env::var("RUSTUDIO_DATASTORE_MEMORY_ONLY").as_deref() == Ok("1") {
        return None;
    }
    // The pinned savefile folder (offline project / beside the exe)
    // wins over the test folder, the env override and the state folder.
    #[cfg(test)]
    let base_dir = datastore_savefile_dir()
        .or_else(|| TEST_DATASTORE_DIR.with(|c| c.borrow().clone()))?;
    #[cfg(not(test))]
    let base_dir = match datastore_savefile_dir().or_else(|| {
        std::env::var_os("RUSTUDIO_LOCAL_DATASTORE_DIR")
            .filter(|v| !v.is_empty())
            .map(std::path::PathBuf::from)
    }) {
        Some(dir) => dir,
        // An exported standalone's savefile is pinned beside the exe; if
        // that pin is ever missing it stays in memory rather than writing
        // to the rustudio appdata state folder.
        None if crate::standalone::is_standalone()
            || rustudio_core::assets::standalone_offline_dir().is_some() =>
        {
            return None;
        }
        None => rustudio_core::paths::state().join("rustudio").join("datastores"),
    };
    Some(base_dir.join(local_datastore_name(lua)))
}

#[cfg(target_arch = "wasm32")]
fn local_datastore_file(_lua: &Lua) -> Option<std::path::PathBuf> {
    None
}

pub fn install(lua: &Lua) -> mlua::Result<()> {
    let universe = PLAY_UNIVERSE.load(std::sync::atomic::Ordering::Relaxed);
    // A pinned savefile folder (offline project / standalone) always
    // means local DataStores on disk, whatever universe the place
    // emulates.
    let local_mode = local_mode_for(universe) || datastore_savefile_dir().is_some();
    // An unpublished place in the studio (no universe, no offline
    // project savefile) gets a temporal in-memory DataStore instead of
    // the publish error: every call works, the data survives Play
    // restarts within this studio process, and it is deleted when the
    // studio closes without anything reaching disk. A standalone never
    // takes this path (it pins its savefile folder; if that pin were
    // missing its behaviour stays exactly as before), and a published
    // place keeps the live/local decision above.
    let temporal = universe == 0 && !local_mode && !crate::standalone::is_standalone();
    install_mode_ex(lua, local_mode, temporal)
}
fn install_mode(lua: &Lua, local_mode: bool) -> mlua::Result<()> {
    install_mode_ex(lua, local_mode, false)
}
/// `temporal` routes only DataStores to the local implementation backed
/// by [`TEMPORAL_DATASTORES`]; MemoryStores, Messaging and Config keep
/// whatever `local_mode` says, so their unpublished behaviour is
/// unchanged.
fn install_mode_ex(lua: &Lua, local_mode: bool, temporal: bool) -> mlua::Result<()> {
    let datastore_local = local_mode || temporal;
    lua.set_app_data(State::default());
    lua.set_app_data(budget::Budget::default());
    let create = lua.create_function(|lua, class: String| {
        let r = crate::runtime::ext::create_any(lua, &class)?;
        crate::runtime::inst_value(lua, r)
    })?;
    let key_props = lua.create_function(|lua, (obj, props): (crate::runtime::LInst, Table)| {
        lua.app_data_mut::<State>().unwrap().properties.insert(obj.0, props);
        Ok(())
    })?;
    let encode = lua
        .load("return function(v) return game:GetService('HttpService'):JSONEncode(v) end")
        .eval::<mlua::Function>()?;
    let decode = lua
        .load("return function(s) return game:GetService('HttpService'):JSONDecode(s) end")
        .eval::<mlua::Function>()?;
    let persist_path = local_mode.then(|| local_datastore_file(lua)).flatten();
    let (io_load, io_save): (Value, Value) = if temporal {
        // Like a savefile in memory: the local store loads, refreshes
        // and persists its JSON text through these, so several runtimes
        // of one place (and successive Play sessions) share one database
        // exactly as they would through the file, minus the file. The
        // key is resolved per call from the entered document.
        let load_fn = lua.create_function(|lua, ()| {
            match temporal_datastore_load(&local_datastore_name(lua)) {
                Some(text) => Ok(Value::String(lua.create_string(&text)?)),
                None => Ok(Value::Nil),
            }
        })?;
        let save_fn = lua.create_function(|lua, text: String| {
            temporal_datastore_save(local_datastore_name(lua), text);
            Ok(true)
        })?;
        (Value::Function(load_fn), Value::Function(save_fn))
    } else if let Some(path) = persist_path {
        let load_path = path.clone();
        let save_path = path;
        let load_fn = lua.create_function(move |lua, ()| {
            #[cfg(not(target_arch = "wasm32"))]
            {
                if let Ok(text) = std::fs::read_to_string(&load_path) {
                    return Ok(Value::String(lua.create_string(&text)?));
                }
                // Legacy fallback: a savefile written before the
                // session knew its universe (a standalone profile
                // with no GameId, an offline project first played
                // unpublished) is `scratch.json` in the same folder.
                // When the scoped name is missing, load the scratch
                // file instead of starting empty and orphaning every
                // saved setting; the next write migrates it to the
                // scoped name (io_save always writes there).
                if load_path.file_name().is_some_and(|n| n != "scratch.json") {
                    let legacy = load_path.with_file_name("scratch.json");
                    if let Ok(text) = std::fs::read_to_string(&legacy) {
                        return Ok(Value::String(lua.create_string(&text)?));
                    }
                }
            }
            let _ = (&lua, &load_path);
            Ok(Value::Nil)
        })?;
        // Lazy creation: this is the only place the savefile (and its
        // folder) is created, and the local store calls it only after
        // an actual mutation. Loading/reading a missing savefile just
        // yields nil above; a game with no DataStore writes never
        // creates a blank file.
        let save_fn = lua.create_function(move |_, text: String| {
            #[cfg(not(target_arch = "wasm32"))]
            {
                // Write queue: one save at a time, process-wide.
                let _queue = DATASTORE_WRITE_QUEUE
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                static SAVE_SEQ: std::sync::atomic::AtomicU64 =
                    std::sync::atomic::AtomicU64::new(0);
                let seq = SAVE_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let write = || -> std::io::Result<()> {
                    if let Some(parent) = save_path.parent() {
                        if !parent.as_os_str().is_empty() {
                            std::fs::create_dir_all(parent)?;
                        }
                    }
                    // A savefile that failed to load (corrupt/truncated)
                    // is moved aside once, never silently clobbered by
                    // the first write of a fresh empty database.
                    if let Ok(existing) = std::fs::read_to_string(&save_path) {
                        if !existing.trim().is_empty()
                            && serde_json::from_str::<serde_json::Value>(&existing)
                                .map(|v| !v.is_object())
                                .unwrap_or(true)
                        {
                            let backup = save_path.with_extension(format!(
                                "json.corrupt.{}.{seq}",
                                std::process::id()
                            ));
                            let _ = std::fs::rename(&save_path, &backup);
                            eprintln!(
                                "rustudio: DataStore savefile {} could not be read; \
                                 moved it to {} and started fresh",
                                save_path.display(),
                                backup.display()
                            );
                        }
                    }
                    let tmp = save_path
                        .with_extension(format!("json.tmp.{}.{seq}", std::process::id()));
                    std::fs::write(&tmp, text.as_bytes())?;
                    match std::fs::rename(&tmp, &save_path) {
                        Ok(()) => Ok(()),
                        Err(e) => {
                            let _ = std::fs::remove_file(&tmp);
                            Err(e)
                        }
                    }
                };
                match write() {
                    Ok(()) => return Ok(true),
                    Err(e) => {
                        // Read-only location (a DVD, a locked folder):
                        // say so once and keep running; data lives in
                        // memory this run. The false return tells the
                        // store not to reload over its in-memory writes.
                        static WARNED: std::sync::atomic::AtomicBool =
                            std::sync::atomic::AtomicBool::new(false);
                        if !WARNED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                            eprintln!(
                                "rustudio: could not write DataStore savefile {}: {e} \
                                 (continuing without saving)",
                                save_path.display()
                            );
                        }
                        return Ok(false);
                    }
                }
            }
            let _ = (&save_path, text);
            Ok(true)
        })?;
        (Value::Function(load_fn), Value::Function(save_fn))
    } else {
        (Value::Nil, Value::Nil)
    };
    // The stores' and MessagingService's nesting check (remote_xfer::check_nesting).
    lua.globals().set(
        "__rs_nesting",
        lua.create_function(|_, (v, height): (Value, usize)| crate::runtime::remote_xfer::check_nesting(&v, height))?,
    )?;
    lua.load(local::SOURCE)
        .set_name("=rustudio.data.local")
        .call::<()>((
            datastore_local,
            create.clone(),
            key_props,
            io_load,
            io_save,
            encode.clone(),
            decode,
            temporal,
        ))?;
    let register =
        lua.create_function(
            |lua,
             (obj, pages, on_advance): (
                crate::runtime::LInst,
                Vec<Table>,
                Option<mlua::Function>,
            )| {
                super::pages::register_list(lua, obj.0, pages, on_advance)
            },
        )?;
    let now = lua.create_function(|lua, ()| {
        Ok(lua.app_data_ref::<World>().map(|w| w.time).unwrap_or(0.0))
    })?;
    lua.load(memory::SOURCE)
        .set_name("=rustudio.data.memory")
        .call::<()>((local_mode, create.clone(), register, now, encode.clone()))?;
    let server = lua.load("return function() local r=game:GetService('RunService'); return r:IsServer() and r:IsRunning() end").eval::<mlua::Function>()?;
    let remote = lua.create_table()?;
    lua.set_named_registry_value("rustudio_messaging_remote", remote.clone())?;
    let messaging_local = local_mode || PLAY_UNIVERSE.load(std::sync::atomic::Ordering::Relaxed) == 0;
    lua.load(messaging::SOURCE)
        .set_name("=rustudio.data.messaging")
        .call::<()>((messaging_local, create.clone(), encode, server.clone(), remote))?;
    // ConfigSnapshot.Error / Outdated go onto the instance as typed
    // properties (store::store_metadata); anything else stays in the table.
    let properties = lua.create_function(|lua, (obj, props): (crate::runtime::LInst, Table)| {
        let rest = store::store_metadata(lua, obj.0, &props)?;
        if !rest.is_empty() {
            lua.app_data_mut::<State>().unwrap().properties.insert(obj.0, rest);
        }
        Ok(())
    })?;
    let fire = lua.create_function(
        |lua, (obj, event, args): (crate::runtime::LInst, String, Table)| {
            let args = args
                .sequence_values::<Value>()
                .collect::<mlua::Result<Vec<_>>>()?;
            lua.app_data_mut::<World>()
                .ok_or_else(|| err("the play session has ended"))?
                .fire(obj.0, &event, args);
            Ok(())
        },
    )?;
    let report = lua.create_function(|lua, error: String| {
        if let Some(mut world) = lua.app_data_mut::<World>() {
            world.output.push((rustudio_core::log::Level::Error, error));
        }
        Ok(())
    })?;
    let none = lua
        .load(
            "return Enum and Enum.ConfigSnapshotErrorState and Enum.ConfigSnapshotErrorState.None",
        )
        .eval::<Value>()?;
    lua.load(config::SOURCE)
        .set_name("=rustudio.data.config")
        .call::<()>((local_mode, create, properties, fire, report, server, none))?;
    // Temporal counts as local here so the cloud chunk stays out and
    // cannot overwrite the local store's methods with publish errors.
    store::install(lua, datastore_local)?;
    memory_backend::install(lua, local_mode)?;
    messaging::install_backend(lua, messaging_local)?;
    Ok(())
}
pub fn step(_: &Lua, _: f64) -> mlua::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn data_runtime_integration() {
        use rustudio_core::doc::Document;
        use crate::runtime::{RunMode, Runtime};
        use rbx_dom_weak::InstanceBuilder;
        let mut d = Document::new_place();
        let parent = d
            .find_child(d.dom.root_ref(), "ServerScriptService")
            .unwrap();
        let script = d.dom.insert(parent, InstanceBuilder::new("Script").with_name("DataIntegration").with_property("Source", r#"
local o=Instance.new('DataStoreSetOptions');o:SetMetadata({a={b=1}});local m=o:GetMetadata();m.a.b=2;assert(o:GetMetadata().a.b==1)
local ms=game:GetService('MemoryStoreService');local h=ms:GetHashMap('integration');h:SetAsync('a',1,100);h:SetAsync('b',2,100);assert(h:GetAsync('a')==1)
local p=h:ListItemsAsync(1);assert(typeof(p)=='Instance' and p:GetCurrentPage()[1].key=='a' and not p.IsFinished);p:AdvanceToNextPageAsync();assert(p.IsFinished and p:GetCurrentPage()[1].key=='b')
local q=ms:GetQueue('integration');q:AddAsync('item',100,1);local values,id=q:ReadAsync(1,false,0);assert(values[1]=='item');q:RemoveAsync(id);assert(q:GetSizeAsync()==0)
local cs=game:GetService('ConfigService');cs:SetTestingValue('a',1);local s=cs:GetConfigAsync();assert(s:GetValue('a')==1 and s.Error==Enum.ConfigSnapshotErrorState.None and not s.Outdated)
local updates,changes=0,0;s.UpdateAvailable:Connect(function()updates+=1 end);s:GetValueChangedSignal('a'):Connect(function(v)assert(v==2);changes+=1 end)
cs:SetTestingValue('a',2);task.wait();assert(updates==1 and changes==0 and s.Outdated);s:Refresh();task.wait();assert(changes==1 and s:GetValue('a')==2 and not s.Outdated)
local messaging=game:GetService('MessagingService');local received=0;local connection=messaging:SubscribeAsync('integration',function(m)assert(m.Data.value==3 and type(m.Sent)=='number');received+=1 end)
messaging:PublishAsync('integration',{value=3});task.wait();assert(received==1);connection:Disconnect();messaging:PublishAsync('integration',{value=3});task.wait();assert(received==1)
shared.__data_integration_done=true
"#.to_string()));
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Run));
        rt.bind_globals().unwrap();
        install_mode(&rt.lua, true).unwrap();
        rt.run_script(script);
        for _ in 0..300 {
            rt.step(0.1);
        }
        let done = rt
            .lua
            .globals()
            .get::<Table>("shared")
            .unwrap()
            .get::<bool>("__data_integration_done")
            .unwrap_or(false);
        let out = rt.world_mut().unwrap().output.clone();
        assert!(done, "integration did not finish: {out:?}");
    }
    #[test]
    fn messaging_uses_local_mode_when_unpublished() {
        use rustudio_core::doc::Document;
        use crate::runtime::{RunMode, Runtime};
        use rbx_dom_weak::InstanceBuilder;
        PLAY_UNIVERSE.store(0, std::sync::atomic::Ordering::Relaxed);
        let mut d = Document::new_place();
        let parent = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
        let script = d.dom.insert(parent, InstanceBuilder::new("Script").with_name("MsgLocal").with_property("Source", r#"
local m = game:GetService('MessagingService')
local got = 0
local c = m:SubscribeAsync('t', function(msg) if msg.Data == 'hi' then got += 1 end end)
m:PublishAsync('t', 'hi')
task.wait()
c:Disconnect()
shared.__msg_local_got = got
"#.to_string()));
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Run));
        rt.bind_globals().unwrap();
        install_mode(&rt.lua, false).unwrap();
        rt.run_script(script);
        for _ in 0..10 {
            rt.step(0.05);
        }
        let got = rt.lua.globals().get::<Table>("shared").unwrap().get::<i64>("__msg_local_got").unwrap_or(0);
        let out = rt.world_mut().unwrap().output.clone();
        assert_eq!(got, 1, "unpublished MessagingService should deliver locally: {out:?}");
    }
    /// ConfigSnapshot.Error and .Outdated are the snapshot instance's own
    /// typed properties (api-dump.json: ConfigSnapshotErrorState enum, bool),
    /// set by GetConfigAsync and moved by a testing value / Refresh, so they
    /// read through the generic property path, not a domain side table.
    #[test]
    fn config_snapshot_state_is_typed_instance_properties() {
        use crate::runtime::{RunMode, Runtime};
        use rbx_dom_weak::{
            types::{EnumItem, Variant},
            ustr, InstanceBuilder,
        };
        use rustudio_core::doc::Document;
        let mut d = Document::new_place();
        let parent = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
        let script = d.dom.insert(
            parent,
            InstanceBuilder::new("Script").with_property(
                "Source",
                r#"
local cs=game:GetService('ConfigService');cs:SetTestingValue('a',1)
local s=cs:GetConfigAsync();shared.__snapshot=s
assert(s.Error==Enum.ConfigSnapshotErrorState.None and s.Outdated==false)
cs:SetTestingValue('a',2);assert(s.Outdated==true)
shared.__outdated_seen=true
task.wait(0.5)
s:Refresh();assert(s.Outdated==false)
shared.__snapshot_done=true
"#
                .to_string(),
            ),
        );
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Run));
        rt.bind_globals().unwrap();
        install_mode(&rt.lua, true).unwrap();
        rt.run_script(script);
        let stored = |rt: &Runtime, key: &str| {
            let s = rt
                .lua
                .globals()
                .get::<Table>("shared")
                .ok()?
                .get::<crate::runtime::LInst>("__snapshot")
                .ok()?
                .0;
            let w = rt.world_mut().unwrap();
            let v = w.d().dom.get_by_ref(s).unwrap().properties.get(&ustr(key)).cloned();
            v
        };
        for _ in 0..3 {
            rt.step(0.05);
        }
        let shared = rt.lua.globals().get::<Table>("shared").unwrap();
        let out = rt.world_mut().unwrap().output.clone();
        assert!(shared.get::<bool>("__outdated_seen").unwrap_or(false), "{out:?}");
        assert_eq!(
            stored(&rt, "Error"),
            Some(Variant::EnumItem(EnumItem { ty: "ConfigSnapshotErrorState".into(), value: 0 }))
        );
        assert_eq!(stored(&rt, "Outdated"), Some(Variant::Bool(true)));
        for _ in 0..30 {
            rt.step(0.05);
        }
        let out = rt.world_mut().unwrap().output.clone();
        assert!(shared.get::<bool>("__snapshot_done").unwrap_or(false), "{out:?}");
        assert_eq!(stored(&rt, "Outdated"), Some(Variant::Bool(false)));
    }
    #[test]
    fn metadata_is_deep_copied() {
        let lua = Lua::new();
        let t: Table = lua.load("return {x={a=1}}").eval().unwrap();
        let c = copy_table(&lua, t.clone(), 0).unwrap();
        t.get::<Table>("x").unwrap().set("a", 2).unwrap();
        assert_eq!(c.get::<Table>("x").unwrap().get::<i32>("a").unwrap(), 1);
        assert!(dictionary(Some(&Value::Integer(1))).is_err());
        let array = lua.load("return {1,2}").eval::<Table>().unwrap();
        assert!(dictionary(Some(&Value::Table(array))).is_err());
    }
    #[test]
    fn local_writes_and_unpublished_errors() {
        let lua = Lua::new();
        lua.load("__rs_lua_methods={}; game={PlaceId=0}; function warn(...) end; function __rs_nesting() end")
            .exec()
            .unwrap();
        lua.load(local::SOURCE).call::<()>(false).unwrap();
        let e = lua
            .load("return __rs_lua_methods.GetDataStore(game,'x')")
            .eval::<Value>()
            .unwrap_err();
        assert!(e
            .to_string()
            .contains("You must publish this place to the web to access DataStore."));
        lua.load(local::SOURCE).call::<()>(true).unwrap();
        lua.load("local d=__rs_lua_methods.GetDataStore(game,'x'); d:SetAsync('k',{n=2}); local v=d:GetAsync('k');v.n=3;assert(d:GetAsync('k').n==2); assert(d:RemoveAsync('k').n==2);assert(d:GetAsync('k')==nil)").exec().unwrap();
        lua.load("game.PlaceId=123").exec().unwrap();
        lua.load(local::SOURCE).call::<()>(false).unwrap();
        let e = lua
            .load("return __rs_lua_methods.GetDataStore(game,'x')")
            .eval::<Value>()
            .unwrap_err();
        assert!(e.to_string().contains("backend is not implemented"));
    }

    /// An unpublished place in the studio (universe 0, no pinned
    /// savefile) gets a temporal in-memory DataStore: no publish error,
    /// the full local API surface, data shared across Play sessions in
    /// the same process, nothing on disk, empty again once the studio
    /// process's map is gone, and no leakage into a different place.
    #[test]
    fn unpublished_studio_datastore_is_temporal_in_memory() {
        use rbx_dom_weak::InstanceBuilder;
        use rustudio_core::doc::Document;
        use crate::runtime::{RunMode, Runtime};

        PLAY_UNIVERSE.store(0, std::sync::atomic::Ordering::Relaxed);
        assert!(datastore_savefile_dir().is_none());
        let tmp_dir = std::env::temp_dir().join(format!(
            "rustudio_ds_temporal_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let place_path = tmp_dir.join("temporal-place");
        let other_path = tmp_dir.join("other-place");

        // One Play session: a fresh Runtime, installed through the same
        // `install` the studio path uses (Runtime::new already ran it;
        // running it again pins the mode for this test).
        let run_session = |path: &std::path::Path, src: &str| -> Vec<String> {
            let mut d = Document::new_place();
            d.path = Some(path.to_path_buf());
            let parent = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
            let script = d.dom.insert(
                parent,
                InstanceBuilder::new("Script")
                    .with_name("DSTemporal")
                    .with_property("Source", src.to_string()),
            );
            let rt = Runtime::new().unwrap();
            rt.enter(World::new(d, RunMode::Run));
            rt.bind_globals().unwrap();
            install(&rt.lua).unwrap();
            rt.run_script(script);
            for _ in 0..200 {
                rt.step(0.05);
            }
            let done = rt
                .lua
                .globals()
                .get::<Table>("shared")
                .unwrap()
                .get::<Option<bool>>("ds_ok")
                .unwrap_or(None);
            let out = rt.world_mut().unwrap().output.clone();
            assert_eq!(done, Some(true), "datastore script failed: {out:?}");
            out.into_iter().map(|(_, t)| t).collect()
        };

        // Play 1: every call works unpublished, across scopes, ordered,
        // versions, listing and the global store.
        let out = run_session(&place_path, r#"
            assert(game.PlaceId == 0)
            local dss = game:GetService("DataStoreService")
            local ds = dss:GetDataStore("Temporal")
            assert(ds:GetAsync("profile") == nil)
            local v1 = ds:SetAsync("profile", { gold = 10 })
            assert(type(v1) == "string")
            assert(ds:UpdateAsync("profile", function(old) return { gold = old.gold + 5 } end).gold == 15)
            assert(ds:IncrementAsync("counter", 3) == 3)
            ds:SetAsync("temp", 1)
            assert(ds:RemoveAsync("temp") == 1 and ds:GetAsync("temp") == nil)
            dss:GetDataStore("Temporal", "alt"):SetAsync("profile", { gold = 99 })
            local opts = Instance.new("DataStoreOptions")
            opts.AllScopes = true
            assert(dss:GetDataStore("Temporal", nil, opts):GetAsync("alt/profile").gold == 99)
            local ods = dss:GetOrderedDataStore("TemporalScores")
            ods:SetAsync("a", 10)
            ods:SetAsync("b", 30)
            local rows = ods:GetSortedAsync(false, 10):GetCurrentPage()
            assert(#rows == 2 and rows[1].key == "b" and rows[2].key == "a")
            assert(dss:GetGlobalDataStore():SetAsync("g", 7) ~= nil)
            local names = {}
            for _, info in ipairs(dss:ListDataStoresAsync("", 10):GetCurrentPage()) do
                names[info.DataStoreName] = true
            end
            assert(names.Temporal)
            local versions = ds:ListVersionsAsync("profile", Enum.SortDirection.Descending, 0, 0, 10):GetCurrentPage()
            assert(#versions == 2 and versions[1].Version ~= v1)
            assert(ds:GetVersionAsync("profile", v1).gold == 10)
            -- MemoryStore behaviour is unchanged: still unpublished there
            -- (the handle opens; using it errors).
            local hash = game:GetService("MemoryStoreService"):GetHashMap("x")
            local ok, err = pcall(function() return hash:GetAsync("k") end)
            assert(not ok and string.find(tostring(err), "publish this place", 1, true))
            shared.ds_ok = true
        "#);
        assert!(
            out.iter().any(|t| t.contains("kept in memory for this studio session only")),
            "temporal warning should say where the data lives: {out:?}"
        );
        assert_eq!(
            std::fs::read_dir(&tmp_dir).unwrap().count(),
            0,
            "temporal DataStores must not write anything to disk"
        );

        // Play 2 in the same studio process: the data is still there.
        run_session(&place_path, r#"
            local dss = game:GetService("DataStoreService")
            assert(dss:GetDataStore("Temporal"):GetAsync("profile").gold == 15)
            assert(dss:GetDataStore("Temporal", "alt"):GetAsync("profile").gold == 99)
            assert(dss:GetDataStore("Temporal"):GetAsync("counter") == 3)
            assert(dss:GetOrderedDataStore("TemporalScores"):GetAsync("b") == 30)
            assert(dss:GetGlobalDataStore():GetAsync("g") == 7)
            shared.ds_ok = true
        "#);

        // A different unpublished place in the same studio sees none of it.
        run_session(&other_path, r#"
            local dss = game:GetService("DataStoreService")
            assert(dss:GetDataStore("Temporal"):GetAsync("profile") == nil)
            shared.ds_ok = true
        "#);

        // Studio closed and reopened (the process-global map is gone):
        // fresh and empty, still no publish error, still nothing on disk.
        clear_temporal_datastores();
        run_session(&place_path, r#"
            local dss = game:GetService("DataStoreService")
            assert(dss:GetDataStore("Temporal"):GetAsync("profile") == nil)
            assert(dss:GetOrderedDataStore("TemporalScores"):GetAsync("b") == nil)
            shared.ds_ok = true
        "#);
        assert_eq!(std::fs::read_dir(&tmp_dir).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn studio_access_to_apis_controls_local_mode() {
        use rustudio_core::experience_security::{self, ExperienceSecurity};
        let uid = 987_654_321u64;
        experience_security::clear_security();
        assert!(local_mode_for(uid));
        experience_security::set_security(ExperienceSecurity {
            universe_id: uid,
            studio_access_to_apis_allowed: true,
            allow_third_party_sales: false,
            allow_third_party_teleports: false,
            allow_mesh_texture_apis: false,
        });
        assert!(!local_mode_for(uid));
        assert!(local_mode_for(uid + 1));
        experience_security::set_security(ExperienceSecurity {
            universe_id: uid,
            studio_access_to_apis_allowed: false,
            allow_third_party_sales: false,
            allow_third_party_teleports: false,
            allow_mesh_texture_apis: false,
        });
        assert!(local_mode_for(uid));
        experience_security::clear_security();
    }

    #[test]
    fn offline_datastore_disk_persistence_versions_listing_and_all_scopes() {
        use rbx_dom_weak::InstanceBuilder;
        use rustudio_core::doc::Document;
        use crate::runtime::{RunMode, Runtime};

        let tmp_dir = std::env::temp_dir().join(format!(
            "rustudio_ds_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir).unwrap();
        TEST_DATASTORE_DIR.with(|c| *c.borrow_mut() = Some(tmp_dir.clone()));

        let run_session = |src: &str| {
            let mut d = Document::new_place();
            let parent = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
            let script = d.dom.insert(
                parent,
                InstanceBuilder::new("Script")
                    .with_name("DSParity")
                    .with_property("Source", src.to_string()),
            );
            let rt = Runtime::new().unwrap();
            rt.enter(World::new(d, RunMode::Run));
            rt.bind_globals().unwrap();
            install_mode(&rt.lua, true).unwrap();
            rt.run_script(script);
            for _ in 0..400 {
                rt.step(0.05);
            }
            let done = rt
                .lua
                .globals()
                .get::<Table>("shared")
                .unwrap()
                .get::<Option<bool>>("ds_ok")
                .unwrap_or(None);
            let out = rt.world_mut().unwrap().output.clone();
            assert_eq!(done, Some(true), "datastore script failed: {out:?}");
        };

        // Session 1: write across scopes, versions, tombstones, ordered store, and validation checks.
        run_session(r#"
            local dss = game:GetService("DataStoreService")
            local ds = dss:GetDataStore("Players")
            local ds_alt = dss:GetDataStore("Players", "season2")
            local ds_other = dss:GetDataStore("Economy")

            local setOpts = Instance.new("DataStoreSetOptions")
            setOpts:SetMetadata({ tag = "v1" })
            local v1 = ds:SetAsync("p1", { gold = 10 }, { 101 }, setOpts)
            assert(type(v1) == "string")
            local v2 = ds:SetAsync("p1", { gold = 25 }, { 101, 202 })
            assert(type(v2) == "string" and v2 ~= v1)
            ds:SetAsync("p2", { gold = 50 })
            ds:SetAsync("p3", { gold = 75 })
            ds:RemoveAsync("p3")
            ds_alt:SetAsync("p1", { gold = 999 })
            ds_other:SetAsync("rate", 42)

            local incOpts = Instance.new("DataStoreIncrementOptions")
            incOpts:SetMetadata({ reason = "bonus" })
            local nv, ninfo = ds_other:IncrementAsync("rate", 8, { 7 }, incOpts)
            assert(nv == 50 and ninfo ~= nil and ninfo:GetMetadata().reason == "bonus" and ninfo:GetUserIds()[1] == 7)

            -- OrderedDataStore + validation (no doubles allowed)
            local ods = dss:GetOrderedDataStore("Scores")
            ods:SetAsync("a", 10)
            ods:SetAsync("b", 25)
            ods:SetAsync("c", 50)
            ods:SetAsync("d", 100)
            local ok_dbl = pcall(function() ods:SetAsync("bad", 1.5) end)
            assert(not ok_dbl)

            -- Cyclic table validation
            local cyc = {}
            cyc.self = cyc
            local ok_cyc = pcall(function() ds:SetAsync("cyc", cyc) end)
            assert(not ok_cyc)

            -- Save versions so Session 2 can inspect them via GetVersionAsync / RemoveVersionAsync.
            ds_other:SetAsync("v1_id", v1)
            ds_other:SetAsync("v2_id", v2)
            shared.ds_ok = true
        "#);

        // Session 2 (brand new Runtime): verify disk reload, AllScopes, List*, Versions*, Ordered min/max!
        run_session(r#"
            local dss = game:GetService("DataStoreService")
            local ds = dss:GetDataStore("Players")
            local ds_other = dss:GetDataStore("Economy")

            local p1, p1_info = ds:GetAsync("p1")
            assert(p1 and p1.gold == 25 and p1_info ~= nil and p1_info:GetUserIds()[2] == 202)
            assert(ds:GetAsync("p3") == nil)
            assert(ds_other:GetAsync("rate") == 50)

            -- AllScopes shares backing keys with scoped DataStores.
            local opts = Instance.new("DataStoreOptions")
            opts.AllScopes = true
            local ds_all = dss:GetDataStore("Players", nil, opts)
            assert(ds_all:GetAsync("global/p1").gold == 25)
            assert(ds_all:GetAsync("season2/p1").gold == 999)

            -- ListKeysAsync with prefix, pageSize, cursor, and excludeDeleted.
            local kp = ds:ListKeysAsync("p", 1, nil, true)
            local first_keys = {}
            while true do
                for _, item in ipairs(kp:GetCurrentPage()) do
                    table.insert(first_keys, item.KeyName)
                end
                if kp.IsFinished then break end
                assert(kp.Cursor ~= "")
                kp:AdvanceToNextPageAsync()
            end
            assert(#first_keys == 2 and first_keys[1] == "p1" and first_keys[2] == "p2")

            -- excludeDeleted = false includes deleted p3.
            local kp_all = ds:ListKeysAsync("p", 10, nil, false)
            assert(#kp_all:GetCurrentPage() == 3)

            -- AllScopes ListKeysAsync returns scope-prefixed keys across all scopes.
            local kp_scopes = ds_all:ListKeysAsync("", 10, nil, true)
            local seen = {}
            for _, item in ipairs(kp_scopes:GetCurrentPage()) do seen[item.KeyName] = true end
            assert(seen["global/p1"] and seen["global/p2"] and seen["season2/p1"] and not seen["global/p3"])

            -- ListDataStoresAsync
            local sp = dss:ListDataStoresAsync("", 1)
            local snames = {}
            while true do
                for _, info in ipairs(sp:GetCurrentPage()) do
                    table.insert(snames, info.DataStoreName)
                    assert(info.CreatedTime > 0 and info.UpdatedTime >= info.CreatedTime)
                end
                if sp.IsFinished then break end
                sp:AdvanceToNextPageAsync()
            end
            assert(#snames == 2 and snames[1] == "Economy" and snames[2] == "Players")

            -- GetVersionAsync, GetVersionAtTimeAsync, ListVersionsAsync, RemoveVersionAsync
            local v1 = ds_other:GetAsync("v1_id")
            local v2 = ds_other:GetAsync("v2_id")
            local old_val, old_info = ds:GetVersionAsync("p1", v1)
            assert(old_val and old_val.gold == 10 and old_info:GetMetadata().tag == "v1")
            local at_val = ds:GetVersionAtTimeAsync("p1", old_info.UpdatedTime + 100000)
            assert(at_val and at_val.gold == 25)

            local vp = ds:ListVersionsAsync("p1", Enum.SortDirection.Descending, 0, 0, 10)
            local vers = vp:GetCurrentPage()
            assert(#vers == 2 and vers[1].Version == v2 and vers[2].Version == v1 and not vers[1].IsDeleted)

            local vp_del = ds:ListVersionsAsync("p3", Enum.SortDirection.Descending, 0, 0, 10)
            local dvers = vp_del:GetCurrentPage()
            assert(#dvers == 2 and dvers[1].IsDeleted == true and dvers[2].IsDeleted == false)

            ds:RemoveVersionAsync("p1", v1)
            assert(ds:GetVersionAsync("p1", v1) == nil)

            -- OrderedDataStore:GetSortedAsync with minValue / maxValue
            local ods = dss:GetOrderedDataStore("Scores")
            local sorted = ods:GetSortedAsync(false, 10, 20, 60)
            local rows = sorted:GetCurrentPage()
            assert(#rows == 2 and rows[1].key == "c" and rows[1].value == 50 and rows[2].key == "b" and rows[2].value == 25)

            shared.ds_ok = true
        "#);

        TEST_DATASTORE_DIR.with(|c| *c.borrow_mut() = None);
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }
    /// Async methods must yield: a caller that queues a request, starts
    /// it, and only waits for the completion signal if it has not already
    /// finished (a common queue pattern) otherwise sees every successful
    /// read as a failure and retries it. Also covers the generic API
    /// surface end to end: tables, scope, ordered, update nil-abort,
    /// increment, OnUpdate, lazy savefile creation, corrupt-savefile
    /// backup, and persistence across a fresh runtime.
    #[test]
    fn local_async_yields_and_api_surface() {
        use rbx_dom_weak::InstanceBuilder;
        use rustudio_core::doc::Document;
        use crate::runtime::{RunMode, Runtime};

        let tmp_dir = std::env::temp_dir().join(format!(
            "rustudio_ds_yield_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir).unwrap();
        TEST_DATASTORE_DIR.with(|c| *c.borrow_mut() = Some(tmp_dir.clone()));

        let run_session = |src: &str| {
            let mut d = Document::new_place();
            let parent = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
            let script = d.dom.insert(
                parent,
                InstanceBuilder::new("Script")
                    .with_name("DSYield")
                    .with_property("Source", src.to_string()),
            );
            let rt = Runtime::new().unwrap();
            rt.enter(World::new(d, RunMode::Run));
            rt.bind_globals().unwrap();
            install_mode(&rt.lua, true).unwrap();
            rt.run_script(script);
            for _ in 0..200 {
                rt.step(0.05);
            }
            let done = rt
                .lua
                .globals()
                .get::<Table>("shared")
                .unwrap()
                .get::<Option<bool>>("ds_ok")
                .unwrap_or(None);
            let out = rt.world_mut().unwrap().output.clone();
            assert_eq!(done, Some(true), "datastore script failed: {out:?}");
        };

        // Read-only session: no savefile may be created by reads.
        run_session(r#"
            local ds = game:GetService("DataStoreService"):GetDataStore("YieldStore")
            assert(ds:GetAsync("missing") == nil)
            shared.ds_ok = true
        "#);
        assert_eq!(
            std::fs::read_dir(&tmp_dir).unwrap().count(),
            0,
            "reading must not create a savefile"
        );

        run_session(r#"
            local dss = game:GetService("DataStoreService")
            local ds = dss:GetDataStore("YieldStore")
            local scoped = dss:GetDataStore("YieldStore", "alt")
            ds:SetAsync("profile", { arr = { 1, 2, 3 }, nested = { x = "y" }, flag = false })
            scoped:SetAsync("profile", { arr = { 9 } })

            -- The queue pattern: start the request, wait only if unfinished.
            local function queue(fn)
                local item = { Finished = false }
                local ev = Instance.new("BindableEvent")
                task.spawn(function()
                    local ok, ret = pcall(fn)
                    item.Finished = true
                    ev:Fire(ok, ret)
                end)
                if not item.Finished then return ev.Event:Wait() end
                return nil
            end
            local ok, value = queue(function() return ds:GetAsync("profile") end)
            assert(ok == true and value.arr[2] == 2 and value.nested.x == "y" and value.flag == false)
            assert(scoped:GetAsync("profile").arr[1] == 9)

            -- A spawned read resumes after the spawner continues.
            local order = {}
            task.spawn(function()
                local v = ds:GetAsync("profile")
                table.insert(order, "got")
            end)
            table.insert(order, "spawned")
            task.wait(0.2)
            assert(order[1] == "spawned" and order[2] == "got")

            -- UpdateAsync: nil transform aborts without writing.
            local aborted = ds:UpdateAsync("counter", function(old) return nil end)
            assert(aborted == nil and ds:GetAsync("counter") == nil)
            assert(ds:UpdateAsync("counter", function(old) return (old or 0) + 5 end) == 5)
            assert(ds:IncrementAsync("counter", 2) == 7)
            assert(ds:RemoveAsync("counter") == 7)
            assert(ds:GetAsync("counter") == nil)

            -- Ordered store + BatchGetAsync; GetSortedAsync is ordered-only.
            local ods = dss:GetOrderedDataStore("YieldScores")
            ods:SetAsync("a", 10)
            ods:SetAsync("b", 30)
            assert(ods:IncrementAsync("a", 5) == 15)
            local batch = ods:BatchGetAsync({ "a", "b", "missing" })
            assert(batch.a.value == 15 and batch.b.value == 30 and batch.missing == nil)
            assert(not pcall(function() return ds:GetSortedAsync(true, 10) end))

            -- OnUpdate: initial value, then changes; connection returns at once.
            local seen = {}
            local conn = ds:OnUpdate("profile", function(v) table.insert(seen, v) end)
            task.wait(0.2)
            assert(#seen == 1 and seen[1].nested.x == "y")
            ds:SetAsync("profile", { arr = { 4 }, nested = { x = "z" }, flag = true })
            task.wait(0.2)
            assert(#seen == 2 and seen[2].nested.x == "z")
            conn:Disconnect()
            shared.ds_ok = true
        "#);
        let savefiles: Vec<_> = std::fs::read_dir(&tmp_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .collect();
        assert_eq!(savefiles.len(), 1, "first write creates exactly one savefile");
        let savefile = savefiles[0].path();

        // Fresh runtime: values survive the restart, scope included.
        run_session(r#"
            local dss = game:GetService("DataStoreService")
            local v = dss:GetDataStore("YieldStore"):GetAsync("profile")
            assert(v.arr[1] == 4 and v.nested.x == "z" and v.flag == true)
            assert(dss:GetDataStore("YieldStore", "alt"):GetAsync("profile").arr[1] == 9)
            assert(dss:GetOrderedDataStore("YieldScores"):GetAsync("b") == 30)
            shared.ds_ok = true
        "#);

        // Corrupt savefile: reads yield an empty store without touching
        // the file; the first write moves it aside instead of clobbering.
        std::fs::write(&savefile, b"not json {").unwrap();
        run_session(r#"
            local ds = game:GetService("DataStoreService"):GetDataStore("YieldStore")
            assert(ds:GetAsync("profile") == nil)
            ds:SetAsync("fresh", 1)
            assert(ds:GetAsync("fresh") == 1)
            shared.ds_ok = true
        "#);
        let names: Vec<String> = std::fs::read_dir(&tmp_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            names.iter().any(|n| n.contains(".corrupt.")),
            "corrupt savefile should be backed up, got {names:?}"
        );
        assert!(
            std::fs::read_to_string(&savefile)
                .map(|t| t.contains("fresh"))
                .unwrap_or(false)
        );

        TEST_DATASTORE_DIR.with(|c| *c.borrow_mut() = None);
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    /// The generic settings pattern real places use: probe the store
    /// with a pcall'd read, and only save when the probe succeeded
    /// and the place presents a published identity
    /// (`game.CreatorId ~= 0`); settings/permissions tables are saved
    /// whole on change and read back on the next start. Proves the
    /// write -> fresh runtime -> read round trip on disk, nested and
    /// user-id-keyed tables included, plus the legacy scratch
    /// savefile migration, the version-history cap, and a read-only
    /// savefile warning instead of failing silently.
    #[test]
    fn settings_pattern_persists_and_legacy_savefile_migrates() {
        use rbx_dom_weak::{types::Variant, ustr, InstanceBuilder};
        use rustudio_core::doc::Document;
        use crate::runtime::{RunMode, Runtime};

        let tmp_dir = std::env::temp_dir().join(format!(
            "rustudio_ds_settings_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir).unwrap();
        TEST_DATASTORE_DIR.with(|c| *c.borrow_mut() = Some(tmp_dir.clone()));
        // A scoped savefile name, as a standalone/offline session with
        // a known universe gets.
        PLAY_UNIVERSE.store(777_001, std::sync::atomic::Ordering::Relaxed);

        let run_session = |src: &str| -> Vec<String> {
            let mut d = Document::new_place();
            // The published identity a local session presents (the
            // player layer sets it; see set_place_ids).
            let root = d.dom.root_ref();
            d.dom
                .get_by_ref_mut(root)
                .unwrap()
                .properties
                .insert(ustr("CreatorId"), Variant::Int64(4242));
            let parent = d.find_child(root, "ServerScriptService").unwrap();
            let script = d.dom.insert(
                parent,
                InstanceBuilder::new("Script")
                    .with_name("DSSettings")
                    .with_property("Source", src.to_string()),
            );
            let rt = Runtime::new().unwrap();
            rt.enter(World::new(d, RunMode::Run));
            rt.bind_globals().unwrap();
            install_mode(&rt.lua, true).unwrap();
            rt.run_script(script);
            for _ in 0..300 {
                rt.step(0.05);
            }
            let done = rt
                .lua
                .globals()
                .get::<Table>("shared")
                .unwrap()
                .get::<Option<bool>>("ds_ok")
                .unwrap_or(None);
            let out = rt.world_mut().unwrap().output.clone();
            assert_eq!(done, Some(true), "datastore script failed: {out:?}");
            out.into_iter().map(|(_, t)| t).collect()
        };

        // Session 1: probe, then save settings + permissions whole.
        run_session(r#"
            local dss = game:GetService("DataStoreService")
            local ok = pcall(function() return dss:GetDataStore("SettingsStore"):GetAsync("probe") end)
            local data_available = ok
            assert(data_available, "probe read must succeed in a local session")
            local function save(key, value)
                if game.CreatorId ~= 0 and data_available then
                    dss:GetDataStore("SettingsStore"):SetAsync(key, value)
                    return true
                end
                return false
            end
            local settings = { speed = 42, label = "fast", flags = { a = true, b = false }, list = { 1, 2.5, "three" } }
            assert(save("Settings", settings))
            local perms = { global = { can_edit = false }, ["4242"] = { can_edit = true, level = 3 } }
            assert(save("Permissions", perms))
            local big = {}
            for i = 1, 500 do big["k" .. i] = { n = i, s = "v" .. i } end
            assert(save("Big", big))
            shared.ds_ok = true
        "#);
        let scoped = tmp_dir.join("universe-777001.json");
        assert!(scoped.is_file(), "scoped savefile written: {:?}", std::fs::read_dir(&tmp_dir).unwrap().filter_map(|e| e.ok().map(|e| e.file_name())).collect::<Vec<_>>());

        // Session 2 (fresh runtime = restart): everything reads back.
        run_session(r#"
            local ds = game:GetService("DataStoreService"):GetDataStore("SettingsStore")
            local settings = ds:GetAsync("Settings")
            assert(settings.speed == 42 and settings.label == "fast")
            assert(settings.flags.a == true and settings.flags.b == false)
            assert(settings.list[2] == 2.5 and settings.list[3] == "three")
            local perms = ds:GetAsync("Permissions")
            assert(perms.global.can_edit == false and perms["4242"].can_edit == true and perms["4242"].level == 3)
            local big = ds:GetAsync("Big")
            assert(big.k1.n == 1 and big.k500.s == "v500")
            -- Version history is capped, latest always kept.
            for i = 1, 105 do ds:SetAsync("counter", i) end
            assert(ds:GetAsync("counter") == 105)
            local versions = ds:ListVersionsAsync("counter", Enum.SortDirection.Descending, 0, 0, 100):GetCurrentPage()
            assert(#versions == 100, "versions capped at 100, got " .. #versions)
            shared.ds_ok = true
        "#);

        // Legacy migration: only a scratch savefile exists (written
        // before the universe was known); its data loads and the next
        // write migrates it to the scoped name.
        std::fs::remove_file(&scoped).unwrap();
        std::fs::write(
            tmp_dir.join("scratch.json"),
            r#"{"version_n":1,"standard":{"SettingsStore":{"name":"SettingsStore","created":1,"updated":1,"keys":{"global/Settings":{"created":1,"current":1,"versions":[{"version":"v1","value":{"speed":7},"created":1,"updated":1,"ids":[],"metadata":[],"deleted":false}]}}}},"ordered":{}}"#,
        )
        .unwrap();
        run_session(r#"
            local ds = game:GetService("DataStoreService"):GetDataStore("SettingsStore")
            assert(ds:GetAsync("Settings").speed == 7, "legacy scratch data loads")
            ds:SetAsync("Settings", { speed = 8 })
            shared.ds_ok = true
        "#);
        let migrated = std::fs::read_to_string(&scoped).unwrap();
        assert!(migrated.contains("\"speed\":8"), "write migrated to scoped savefile");

        // Read-only savefile location: the write is kept in memory
        // for the session and warned about, never silently dropped.
        let blocked = tmp_dir.join("blocked");
        std::fs::write(&blocked, b"a file, not a folder").unwrap();
        TEST_DATASTORE_DIR.with(|c| *c.borrow_mut() = Some(blocked.join("sub")));
        let out = run_session(r#"
            local ds = game:GetService("DataStoreService"):GetDataStore("SettingsStore")
            ds:SetAsync("Settings", { speed = 9 })
            assert(ds:GetAsync("Settings").speed == 9, "in-memory value kept")
            shared.ds_ok = true
        "#);
        assert!(
            out.iter().any(|t| t.contains("could not be written")),
            "read-only savefile warns: {out:?}"
        );

        PLAY_UNIVERSE.store(0, std::sync::atomic::Ordering::Relaxed);
        TEST_DATASTORE_DIR.with(|c| *c.borrow_mut() = None);
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

}
