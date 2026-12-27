// Extracts the Export Profiles popup code verbatim from
// src/standalone_ui.rs (between the POPUP-RENDER-HARNESS markers)
// so the harness screenshots exercise the shipped code, not a copy.
use std::path::PathBuf;

fn main() {
    let src = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../src/standalone_ui.rs");
    println!("cargo:rerun-if-changed={}", src.display());
    let text = std::fs::read_to_string(&src).expect("read src/standalone_ui.rs");
    let begin = text
        .find("// POPUP-RENDER-HARNESS:BEGIN")
        .expect("begin marker in standalone_ui.rs");
    let end = text
        .find("// POPUP-RENDER-HARNESS:END")
        .expect("end marker in standalone_ui.rs");
    assert!(begin < end, "popup harness markers out of order");
    let region = &text[begin..end];
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("popup.rs");
    std::fs::write(&out, region).expect("write extracted popup code");
}
