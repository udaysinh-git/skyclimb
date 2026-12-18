// sherpa-onnx ships its Windows static libraries built with /MT (static CRT), while Rust's
// msvc target links the dynamic CRT. Keep the dynamic CRT and drop the static default lib so
// the linker does not pull both in (LNK4098). Applies to this crate's binary, tests and examples.
fn main() {
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg=/NODEFAULTLIB:libcmt.lib");
    }
}
