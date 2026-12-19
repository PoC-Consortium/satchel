//! Embeds the shipped coin packs (`coins/<id>/coin.toml` + icon) listed in
//! `coins/index.toml`, in that order, as `SHIPPED`.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

fn main() {
    let coins = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("../coins");
    println!("cargo:rerun-if-changed={}", coins.display());

    let index_path = coins.join("index.toml");
    let index: toml::Table = read(&index_path).parse().unwrap_or_else(|e| {
        panic!("{}: {e}", index_path.display());
    });
    let shipped = index
        .get("shipped")
        .and_then(|v| v.as_array())
        .unwrap_or_else(|| panic!("{}: missing `shipped = [...]`", index_path.display()));

    let mut out = String::from("pub const SHIPPED: &[Pack] = &[\n");
    let mut seen = Vec::new();
    for id in shipped {
        let id = id
            .as_str()
            .unwrap_or_else(|| panic!("{}: `shipped` holds a non-string", index_path.display()));
        assert!(!seen.contains(&id), "coin pack {id:?} is listed twice");
        seen.push(id);
        let dir = coins.join(id);
        let pack_path = dir.join("coin.toml");
        let pack: toml::Table = read(&pack_path)
            .parse()
            .unwrap_or_else(|e| panic!("{}: {e}", pack_path.display()));
        let str_field = |key: &str| pack.get(key).and_then(|v| v.as_str());
        assert_eq!(
            str_field("coin_id"),
            Some(id),
            "{}: coin_id must equal the folder name",
            pack_path.display()
        );
        assert_eq!(
            pack.get("pack_version").and_then(|v| v.as_integer()),
            Some(1),
            "{}: pack_version must be 1",
            pack_path.display()
        );
        let icon = match str_field("icon") {
            Some(name) => {
                let icon_path = dir.join(name);
                assert!(
                    icon_path.is_file(),
                    "{}: icon {name:?} not found",
                    pack_path.display()
                );
                format!(
                    "Some(Icon {{ file_name: {name:?}, bytes: include_bytes!({:?}) }})",
                    display(&icon_path)
                )
            }
            None => "None".to_string(),
        };
        writeln!(
            out,
            "    Pack {{ id: {id:?}, toml: include_str!({:?}), icon: {icon} }},",
            display(&pack_path)
        )
        .unwrap();
    }
    out.push_str("];\n");
    let dest = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("shipped.rs");
    std::fs::write(dest, out).unwrap();
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("reading {}: {e}", path.display()))
}

/// An absolute path usable inside `include_str!` on every platform.
fn display(path: &Path) -> String {
    path.canonicalize()
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
        .display()
        .to_string()
        .trim_start_matches(r"\\?\")
        .replace('\\', "/")
}
