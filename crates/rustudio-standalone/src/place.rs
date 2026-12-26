//! Script bytecode transformation for exported places.

use rbx_dom_weak::types::{Ref, Variant};
use rbx_dom_weak::ustr;

/// Returns the place with every `Script`/`LocalScript`/`ModuleScript`
/// `Source` pre-compiled to Luau bytecode and stored as a
/// [`Variant::BinaryString`], serialized back to binary `.rbxl` form.
///
/// The compiler options match the engine's Play compiler
/// (`rustudio-engine`'s `bytecode_cache::compiler_with_opt(2)`), so the
/// bytecode is what the runtime would have produced from the source.
/// A script that fails to compile is an error naming the script; nothing
/// is silently left as source. Scripts whose `Source` is already a
/// `BinaryString` are left alone.
///
/// Bytecode compilation is mandatory for exported places: the legacy
/// `bytecode` argument is kept for call-site compatibility and ignored,
/// so `false` no longer passes script source through.
///
/// Loader note: binary serialization writes a `BinaryString` `Source` as
/// a plain string chunk, and a stock `rbx_binary` deserialize with the
/// reflection database reads `Source` back as a lossy UTF-8 `String`,
/// which would corrupt the bytecode. Whoever loads an exported place
/// must preserve the raw bytes (deserialize without the reflection
/// database, or special-case `Source`) and hand the bytecode to Luau.
pub fn transform_place_scripts(rbxl: &[u8], _bytecode: bool) -> Result<Vec<u8>, String> {
    // `_bytecode` is ignored on purpose: bytecode is mandatory (see
    // module/function docs), there is no source pass-through opt-out.
    let mut dom = rbx_binary::from_reader(std::io::Cursor::new(rbxl))
        .map_err(|e| format!("could not parse place: {e}"))?;

    struct Job {
        referent: Ref,
        label: String,
        source: String,
    }
    let mut jobs = Vec::new();
    for instance in dom.descendants() {
        if !matches!(&*instance.class, "Script" | "LocalScript" | "ModuleScript") {
            continue;
        }
        if let Some(Variant::String(source)) = instance.properties.get(&ustr("Source")) {
            jobs.push(Job {
                referent: instance.referent(),
                label: format!(
                    "{} '{}' ({})",
                    &*instance.class,
                    instance.name,
                    dom.full_path_of(instance.referent(), ".")
                ),
                source: source.clone(),
            });
        }
    }

    let compiler = mlua::chunk::Compiler::new()
        .set_optimization_level(2)
        .set_debug_level(1)
        .set_vector_ctor("Vector3.new")
        .set_vector_type("Vector3")
        .set_mutable_globals([
            "Game",
            "Workspace",
            "_G",
            "game",
            "plugin",
            "script",
            "shared",
            "workspace",
        ]);
    for job in jobs {
        let compiled = compiler
            .compile(&job.source)
            .map_err(|e| format!("could not compile {}: {e}", job.label))?;
        if let Some(instance) = dom.get_by_ref_mut(job.referent) {
            // BinaryString Source does not survive the reflection-DB
            // binary reader (lossy UTF-8), so bytecode rides in a String
            // with a marker prefix + base64; the engine loader decodes
            // it back to a binary chunk (runtime.rs BYTECODE_SOURCE_PREFIX).
            instance.properties.insert(
                ustr("Source"),
                Variant::String(
                    format!("\\0RUSTUDIO-BYTECODE-V1:{}", base64_encode(&compiled)).into(),
                ),
            );
        }
    }

    let tops: Vec<Ref> = dom.root().children().to_vec();
    let mut out = Vec::new();
    // The bundled reflection database has a known broken migration that
    // makes the serializer panic on some classes (the studio works around
    // it with a sanitized database this crate cannot depend on); turn a
    // panic into an export error instead of crashing the wizard.
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        rbx_binary::to_writer(&mut out, &dom, &tops)
    }));
    match result {
        Ok(Ok(())) => Ok(out),
        Ok(Err(e)) => Err(format!("could not serialize place: {e}")),
        Err(_) => Err(
            "could not serialize place: the binary serializer panicked on this place"
                .to_string(),
        ),
    }
}

fn base64_encode(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        out.push(T[(b[0] >> 2) as usize] as char);
        out.push(T[(((b[0] & 3) << 4) | (b[1] >> 4)) as usize] as char);
        out.push(if chunk.len() > 1 { T[(((b[1] & 15) << 2) | (b[2] >> 6)) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { T[(b[2] & 63) as usize] as char } else { '=' });
    }
    out
}
