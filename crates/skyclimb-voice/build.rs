// sherpa-onnx ships its Windows static libraries built with /MT (static CRT), while Rust's
// msvc target links the dynamic CRT. Keep the dynamic CRT and drop the static default lib so
// the linker does not pull both in (LNK4098). The app icon goes into the executable too.
include!("../../assets/icon/embed.rs");

fn main() {
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins=/NODEFAULTLIB:libcmt.lib");
    }
    embed_icon(std::path::Path::new("../../assets/icon/skyclimb.ico"));
}
