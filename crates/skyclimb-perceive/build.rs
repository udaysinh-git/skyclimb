// The detector feature links the ONNX Runtime from sherpa-onnx's static libraries, built with /MT
// (static CRT), while Rust's msvc target links the dynamic CRT. Keep the dynamic CRT and drop the
// static default lib so the linker does not pull both in (LNK4098), as the other sherpa crates do.
fn main() {
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") && std::env::var_os("CARGO_FEATURE_DETECTOR").is_some() {
        println!("cargo:rustc-link-arg=/NODEFAULTLIB:libcmt.lib");
    }
}
