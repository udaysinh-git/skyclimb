// Puts the app icon into the executable (see assets/icon/embed.rs).
include!("../../assets/icon/embed.rs");

fn main() {
    embed_icon(std::path::Path::new("../../assets/icon/skyclimb.ico"));
}
