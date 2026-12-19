fn main() {
    // Name, ports and update source come from the selected brand profile.
    brand::emit_build_env();
    tauri_build::build()
}
