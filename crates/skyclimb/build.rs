// Puts the app icon into the executable (see assets/icon/embed.rs).
include!("../../assets/icon/embed.rs");

fn main() {
    // The screen store's icon detector links sherpa-onnx's ONNX Runtime, built with /MT (static
    // CRT); keep Rust's dynamic CRT and drop the static default lib (LNK4098), as the voice app does.
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins=/NODEFAULTLIB:libcmt.lib");
    }
    embed_icon(std::path::Path::new("../../assets/icon/skyclimb.ico"));
}
